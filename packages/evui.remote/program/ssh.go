package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/pem"
	"errors"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"sync"
	"time"

	glider "github.com/tailscale/gliderssh"
	"golang.org/x/crypto/bcrypt"
	"golang.org/x/crypto/ssh"
	"golang.org/x/time/rate"
)

// 每条连接有自己的认证方式。只有 tsnet 核实为同一账号的 22 端口能免密码。
// 同一 Wi-Fi、tsnet 的独立端口都要求额外认证。任何入口都不转发端口。
type sshService struct {
	store     *store
	log       *journal
	bell      *bell
	stop      chan struct{}
	passwords *rate.Limiter

	mu        sync.Mutex
	host      ssh.Signer
	listeners map[string]net.Listener
	trouble   string
	sessions  map[string]*sshClient // 包括握手中的连接，关掉开关时一起结束
	tempHash  string
	tempUntil time.Time
}

type sshClient struct {
	ID    string `json:"id"`
	From  string `json:"from"`
	Who   string `json:"who"`
	Way   string `json:"way"`
	Since int64  `json:"since"`
	Doing string `json:"doing"`

	conn net.Conn
	free bool
}

func newSSH(s *store, j *journal, b *bell) *sshService {
	sh := &sshService{
		store: s, log: j, bell: b, stop: make(chan struct{}),
		listeners: make(map[string]net.Listener), sessions: make(map[string]*sshClient),
		passwords: rate.NewLimiter(rate.Every(3*time.Second), 5),
	}
	go func() {
		t := time.NewTicker(10 * time.Second)
		defer t.Stop()
		for {
			select {
			case <-t.C:
				sh.syncConfig()
			case <-sh.stop:
				return
			}
		}
	}()
	return sh
}

func sshHost(dir string) (ssh.Signer, error) {
	path := filepath.Join(dir, "ssh_host_ed25519_key")
	data, err := os.ReadFile(path)
	if errors.Is(err, os.ErrNotExist) {
		_, key, err := ed25519.GenerateKey(rand.Reader)
		if err != nil {
			return nil, err
		}
		block, err := ssh.MarshalPrivateKey(key, "EvuiOS")
		if err != nil {
			return nil, err
		}
		if err = writeFile(path, pem.EncodeToMemory(block), 0600); err != nil {
			return nil, err
		}
		return ssh.NewSignerFromKey(key)
	}
	if err != nil {
		return nil, err
	}
	return ssh.ParsePrivateKey(data)
}

func sshCredentials(c config) bool { return c.SSH.Password != "" || len(c.SSH.Keys) > 0 }

func (sh *sshService) hasTempPasswordLocked(now time.Time) bool {
	if sh.tempHash != "" && now.Before(sh.tempUntil) {
		return true
	}
	if sh.tempHash != "" {
		sh.tempHash = ""
		sh.tempUntil = time.Time{}
	}
	return false
}

func (sh *sshService) hasAnyCredentialsLocked(c config, now time.Time) bool {
	return sshCredentials(c) || sh.hasTempPasswordLocked(now)
}

func validSSHPort(port int) bool {
	return port >= 1024 && port <= 65535 && port != 2222 && port != 49600 && port != webPort && port != 49603
}

func (sh *sshService) syncConfig() {
	sh.mu.Lock()
	defer sh.mu.Unlock()
	select {
	case <-sh.stop:
		return
	default:
	}
	c := sh.store.get()
	prev := sh.trouble
	sh.trouble = ""
	if c.SSH.On && sh.host == nil {
		key, err := sshHost(sh.store.dir)
		if err != nil {
			sh.trouble = "无法读取或保存车机的 SSH 密钥，命令行未启动"
		} else {
			sh.host = key
		}
	}
	ready := c.SSH.On && sh.host != nil
	now := time.Now()
	hasCreds := sh.hasAnyCredentialsLocked(c, now)
	wanted := map[string]bool{}
	if ready && c.SSH.Wifi && hasCreds && validSSHPort(c.SSH.Port) {
		for ip := range sshWifiAddresses() {
			wanted[net.JoinHostPort(ip.String(), strconv.Itoa(c.SSH.Port))] = true
		}
	}
	changed := false
	for addr, listener := range sh.listeners {
		if !wanted[addr] {
			delete(sh.listeners, addr)
			listener.Close()
			changed = true
		}
	}
	for addr := range wanted {
		if sh.listeners[addr] != nil {
			continue
		}
		ln, err := listenSSHWifi(addr)
		if err != nil {
			sh.trouble = fmt.Sprintf("无法在 Wi-Fi 上使用端口 %d，请检查端口占用和网络权限", c.SSH.Port)
			continue
		}
		sh.listeners[addr] = ln
		go sh.serveWifi(ln)
		changed = true
	}
	for _, client := range sh.sessions {
		if !ready || (!client.free && !hasCreds) ||
			(client.Way == "wifi" && !wanted[client.conn.LocalAddr().String()]) ||
			(client.Way == "tailscale" && (!c.Tailscale.On || (client.free && !c.SSH.Free))) {
			client.conn.Close()
		}
	}
	if changed || prev != sh.trouble {
		sh.bell.ring()
	}
}

func (sh *sshService) close() {
	sh.mu.Lock()
	defer sh.mu.Unlock()
	select {
	case <-sh.stop:
		return
	default:
		close(sh.stop)
	}
	for addr, l := range sh.listeners {
		l.Close()
		delete(sh.listeners, addr)
	}
	for _, s := range sh.sessions {
		s.conn.Close()
	}
}

func (sh *sshService) hasSessions() bool {
	sh.mu.Lock()
	defer sh.mu.Unlock()
	for _, s := range sh.sessions {
		if s.Since != 0 {
			return true
		}
	}
	return false
}

func (sh *sshService) state() map[string]any {
	sh.mu.Lock()
	defer sh.mu.Unlock()
	c := sh.store.get().SSH
	var trouble any
	if sh.trouble != "" {
		trouble = sh.trouble
	}
	fp := ""
	if sh.host != nil {
		fp = ssh.FingerprintSHA256(sh.host.PublicKey())
	}
	ips := []string{}
	for addr := range sh.listeners {
		ip, _, _ := net.SplitHostPort(addr)
		ips = append(ips, ip)
	}
	sort.Strings(ips)
	keys := make([]ownKey, 0, len(c.Keys))
	for _, k := range c.Keys {
		k.Line = ""
		keys = append(keys, k)
	}
	sessions := []sshClient{}
	for _, client := range sh.sessions {
		if client.Since != 0 {
			sessions = append(sessions, *client)
		}
	}
	sort.Slice(sessions, func(i, j int) bool { return sessions[i].Since > sessions[j].Since })
	var tempUntilMs int64
	if sh.hasTempPasswordLocked(time.Now()) {
		tempUntilMs = sh.tempUntil.UnixMilli()
	}
	return map[string]any{"on": c.On, "port": c.Port, "wifi": c.Wifi, "wifi_ips": ips, "free": c.Free, "password": c.Password != "", "temp_password_until": tempUntilMs, "keys": keys, "host_print": fp, "trouble": trouble, "sessions": sessions}
}

// 由 tsnet 调用，owner 必须是核验后的账号，不能从请求头取得。
func (sh *sshService) accept(conn net.Conn, owner string, freePort bool) {
	if owner == "" {
		conn.Close()
		return
	}
	sh.serve(conn, owner, freePort, nil)
}

func (sh *sshService) serve(conn net.Conn, owner string, freePort bool, ln net.Listener) {
	defer conn.Close()
	from, _, err := net.SplitHostPort(conn.RemoteAddr().String())
	if err != nil {
		return
	}
	way := "tailscale"
	if ln != nil {
		way = "wifi"
		owner = from
	}
	client := &sshClient{ID: rand.Text(), From: from, Who: owner, Way: way, Doing: "命令行", conn: conn, free: freePort}
	sh.mu.Lock()
	select {
	case <-sh.stop:
		sh.mu.Unlock()
		return
	default:
	}
	c := sh.store.get()
	host := sh.host
	allowed := c.SSH.On && host != nil && len(sh.sessions) < 16
	if ln != nil {
		allowed = allowed && c.SSH.Wifi && !freePort && sh.listeners[conn.LocalAddr().String()] == ln
	} else {
		allowed = allowed && c.Tailscale.On
	}
	if !allowed || (freePort && !c.SSH.Free) || (!freePort && !sh.hasAnyCredentialsLocked(c, time.Now())) {
		sh.mu.Unlock()
		return
	}
	sh.sessions[client.ID] = client
	sh.mu.Unlock()
	defer func() {
		sh.mu.Lock()
		delete(sh.sessions, client.ID)
		active := client.Since != 0
		sh.mu.Unlock()
		if active {
			sh.log.add(owner + " 断开了 SSH")
		}
	}()

	denied := errors.New("permission denied")
	checkKey := func(user string, key ssh.PublicKey) error {
		current := sh.store.get().SSH
		if current.On && user == "root" {
			line := string(ssh.MarshalAuthorizedKey(key))
			for _, k := range current.Keys {
				if k.Line == line {
					return nil
				}
			}
		}
		return denied
	}
	server := glider.Server{
		HostSigners:       []glider.Signer{host},
		HandshakeTimeout:  20 * time.Second,
		IdleTimeout:       30 * time.Minute,
		ChannelHandlers:   map[string]glider.ChannelHandler{"session": glider.DefaultSessionHandler},
		Handler:           sshShell,
		SubsystemHandlers: map[string]glider.SubsystemHandler{"sftp": sshSFTP},
		ServerConfigCallback: func(glider.Context) *ssh.ServerConfig {
			return &ssh.ServerConfig{
				MaxAuthTries: 5,
				// 客户端询问是否接受公钥后可能很久才签名。期间删除了密钥就不再允许登录。
				VerifiedPublicKeyCallback: func(conn ssh.ConnMetadata, key ssh.PublicKey, p *ssh.Permissions, _ string) (*ssh.Permissions, error) {
					return p, checkKey(conn.User(), key)
				},
				AuthLogCallback: func(_ ssh.ConnMetadata, _ string, err error) {
					if err != nil {
						return
					}
					sh.mu.Lock()
					client.Since = time.Now().UnixMilli()
					sh.mu.Unlock()
					via := "Tailscale"
					if ln != nil {
						via = "同一个 Wi-Fi"
					}
					sh.log.add(owner + " 通过 " + via + " 打开了命令行")
				},
			}
		},
		SessionRequestCallback: func(s glider.Session, kind string) bool {
			if s.User() != "root" {
				return false
			}
			action := "命令行"
			if kind == "subsystem" {
				if s.Subsystem() != "sftp" {
					return false
				}
				action = "文件传输"
			}
			sh.mu.Lock()
			client.Doing = action
			sh.mu.Unlock()
			sh.bell.ring()
			return true
		},
	}
	if freePort {
		server.NoClientAuthHandler = func(ctx glider.Context) error {
			c := sh.store.get()
			if ctx.User() == "root" && c.Tailscale.On && c.SSH.On && c.SSH.Free {
				return nil
			}
			return denied
		}
	} else {
		// 不允许 gliderssh 在无回调的情况下自动免密。每次认证都看最新的设置（支持常规密码 + 30 分钟临时救急密码）。
		server.PublicKeyHandler = func(ctx glider.Context, key glider.PublicKey) error {
			return checkKey(ctx.User(), key)
		}
		server.PasswordHandler = func(ctx glider.Context, password string) bool {
			current := sh.store.get().SSH
			if !current.On || ctx.User() != "root" || len(password) > 72 || !sh.passwords.Allow() {
				return false
			}
			if current.Password != "" && bcrypt.CompareHashAndPassword([]byte(current.Password), []byte(password)) == nil {
				latest := sh.store.get().SSH
				return latest.On && latest.Password == current.Password
			}
			sh.mu.Lock()
			var tempHash string
			if sh.hasTempPasswordLocked(time.Now()) {
				tempHash = sh.tempHash
			}
			sh.mu.Unlock()
			if tempHash != "" && bcrypt.CompareHashAndPassword([]byte(tempHash), []byte(password)) == nil {
				sh.mu.Lock()
				stillValid := sh.hasTempPasswordLocked(time.Now()) && sh.tempHash == tempHash
				sh.mu.Unlock()
				return stillValid && sh.store.get().SSH.On
			}
			return false
		}
	}
	server.HandleConn(conn)
}
