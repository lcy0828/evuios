package main

import (
	"context"
	"crypto/rand"
	"crypto/rsa"
	"encoding/json"
	"fmt"
	"io"
	"math/big"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"golang.org/x/crypto/bcrypt"
	"golang.org/x/crypto/ssh"
)

func (sh *sshService) handle(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		refuse(w, 405, say("请用 POST"))
		return
	}
	read := func(into any) bool {
		d := json.NewDecoder(http.MaxBytesReader(w, r.Body, 64<<10))
		d.DisallowUnknownFields()
		if d.Decode(into) != nil || d.Decode(new(any)) != io.EOF {
			refuse(w, 400, say("请检查输入的内容"))
			return false
		}
		return true
	}
	var err error
	switch r.URL.Path {
	case "/api/ssh":
		var opts sshSettings
		if !read(&opts) {
			return
		}
		err = sh.update(opts)
	case "/api/ssh/keys":
		var q struct{ Text, GitHub string }
		if !read(&q) {
			return
		}
		err = sh.addKeys(r.Context(), strings.TrimSpace(q.Text), strings.TrimSpace(q.GitHub))
	case "/api/ssh/keys/remove":
		var q struct{ ID string }
		if !read(&q) {
			return
		}
		err = sh.store.change(func(c *config) error {
			before := len(c.SSH.Keys)
			c.SSH.Keys = slices.DeleteFunc(c.SSH.Keys, func(k ownKey) bool { return k.ID == q.ID })
			if len(c.SSH.Keys) == before {
				return say("这把密钥已经不存在了")
			}
			return nil
		})
		if err == nil {
			sh.log.add("删除了一把 SSH 公钥")
		}
	case "/api/ssh/keys/usb-scan":
		found := scanUSBSSHKeys(defaultUSBRoots())
		answer(w, map[string]any{"ok": true, "keys": found})
		return
	case "/api/ssh/keys/usb-import":
		var q struct {
			Lines []string `json:"lines"`
			All   bool     `json:"all"`
		}
		if !read(&q) {
			return
		}
		lines := q.Lines
		if q.All {
			for _, item := range scanUSBSSHKeys(defaultUSBRoots()) {
				lines = append(lines, item.Line)
			}
		}
		if len(lines) == 0 {
			refuse(w, 400, say("U 盘中没有找到可导入的 OpenSSH 公钥（*.pub / authorized_keys）"))
			return
		}
		if err = sh.addKeys(r.Context(), strings.Join(lines, "\n"), ""); err != nil {
			refuse(w, 400, err)
			return
		}
		sh.syncConfig()
		sh.bell.ring()
		answer(w, map[string]any{"ok": true, "imported": len(lines)})
		return
	case "/api/ssh/temp-password":
		var q struct {
			Action string `json:"action"`
		}
		if !read(&q) {
			return
		}
		if q.Action == "clear" {
			sh.mu.Lock()
			sh.tempHash = ""
			sh.tempUntil = time.Time{}
			sh.mu.Unlock()
			sh.log.add("关闭了临时 SSH 救急密码")
			sh.syncConfig()
			sh.bell.ring()
			answer(w, map[string]any{"ok": true})
			return
		}
		plain, hash, exp, genErr := generateTempSSHPassword()
		if genErr != nil {
			refuse(w, 500, say("无法生成临时密码"))
			return
		}
		sh.mu.Lock()
		sh.tempHash = hash
		sh.tempUntil = exp
		sh.mu.Unlock()
		sh.log.add("生成了 30 分钟临时 SSH 救急密码")
		sh.syncConfig()
		sh.bell.ring()
		answer(w, map[string]any{"ok": true, "password": plain, "expires_at": exp.UnixMilli()})
		return
	case "/api/ssh/end":
		var q struct{ ID string }
		if !read(&q) {
			return
		}
		sh.mu.Lock()
		if s := sh.sessions[q.ID]; s != nil {
			s.conn.Close()
		}
		sh.mu.Unlock()
	default:
		refuse(w, 404, say("没有这个操作"))
		return
	}
	if err != nil {
		refuse(w, 400, err)
		return
	}
	sh.syncConfig()
	sh.bell.ring()
	answer(w, map[string]any{"ok": true})
}

type sshSettings struct {
	On, Wifi, Free *bool
	Port           *int
	Password       *string
}

func sshPassword(password string) (string, error) {
	if password == "" {
		return "", nil
	}
	classes := map[string]bool{}
	for _, r := range password {
		switch {
		case unicode.IsControl(r):
			return "", say("密码不能包含控制字符")
		case unicode.IsUpper(r):
			classes["upper"] = true
		case unicode.IsLetter(r):
			classes["letter"] = true
		case unicode.IsDigit(r):
			classes["digit"] = true
		case !unicode.IsSpace(r):
			classes["symbol"] = true
		}
	}
	if utf8.RuneCountInString(strings.TrimSpace(password)) < 12 || len(password) > 72 || len(classes) < 2 {
		return "", say("请用至少 12 个字符，混合大小写、数字或符号，最多 72 字节")
	}
	hash, err := bcrypt.GenerateFromPassword([]byte(password), bcrypt.DefaultCost)
	return string(hash), err
}

func (sh *sshService) update(q sshSettings) error {
	if q.Port != nil && !validSSHPort(*q.Port) {
		return say("请选择 1024 到 65535 的端口，避开 2222、49600、49601 和 49603")
	}
	var hash string
	if q.Password != nil {
		h, err := sshPassword(*q.Password)
		if err != nil {
			return err
		}
		hash = h
	}
	err := sh.store.change(func(c *config) error {
		if q.On != nil {
			c.SSH.On = *q.On
		}
		if q.Wifi != nil {
			c.SSH.Wifi = *q.Wifi
		}
		if q.Free != nil {
			c.SSH.Free = *q.Free
		}
		if q.Port != nil {
			c.SSH.Port = *q.Port
		}
		if q.Password != nil {
			c.SSH.Password = hash
		}
		return nil
	})
	if err == nil {
		switch {
		case q.On != nil && *q.On:
			sh.log.add("打开了 SSH")
		case q.On != nil:
			sh.log.add("关闭了 SSH")
		case q.Password != nil && hash == "":
			sh.log.add("删除了 SSH 密码")
		case q.Password != nil:
			sh.log.add("设置了 SSH 密码")
		default:
			sh.log.add("修改了 SSH 连接设置")
		}
	}
	return err
}

var githubLogin = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9-]{0,38}$`)

func sshGitHub(ctx context.Context, user string) (string, error) {
	if !githubLogin.MatchString(user) {
		return "", say("只填 GitHub 用户名，不要填网址")
	}
	req, err := http.NewRequestWithContext(ctx, "GET", "https://github.com/"+user+".keys", nil)
	if err != nil {
		return "", err
	}
	client := http.Client{Timeout: 10 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	res, err := client.Do(req)
	if err != nil {
		return "", say("无法连接 GitHub，请直接粘贴公钥")
	}
	defer res.Body.Close()
	body, err := io.ReadAll(io.LimitReader(res.Body, 65537))
	if err != nil || len(body) > 65536 || res.StatusCode != http.StatusOK {
		return "", say("无法读取此账号的公钥，请核对用户名或直接粘贴公钥")
	}
	return string(body), nil
}

func sshKeys(text, user string) ([]ownKey, error) {
	var keys []ownKey
	for line := range strings.Lines(text) {
		line = strings.TrimSpace(line)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		k, name, opts, _, err := ssh.ParseAuthorizedKey([]byte(line))
		if err != nil || len(opts) != 0 || !strings.HasPrefix(line, k.Type()+" ") {
			return nil, say("请只粘贴 OpenSSH 公钥，每行一把，不含命令、选项或私钥")
		}
		switch k.Type() {
		case ssh.KeyAlgoED25519, ssh.KeyAlgoECDSA256, ssh.KeyAlgoECDSA384, ssh.KeyAlgoECDSA521, ssh.KeyAlgoSKED25519, ssh.KeyAlgoSKECDSA256:
		case ssh.KeyAlgoRSA:
			if k.(ssh.CryptoPublicKey).CryptoPublicKey().(*rsa.PublicKey).N.BitLen() < 2048 {
				return nil, say("RSA 公钥至少需要 2048 位")
			}
		default:
			return nil, say("请使用 ED25519、ECDSA 或 RSA 公钥")
		}
		fp := ssh.FingerprintSHA256(k)
		if user != "" {
			name = fmt.Sprintf("GitHub · %s · %s", user, fp[len(fp)-6:])
		}
		if name == "" {
			name = fp
		}
		if utf8.RuneCountInString(name) > 100 || strings.IndexFunc(name, func(r rune) bool { return !unicode.IsPrint(r) }) >= 0 {
			return nil, say("密钥名称包含特殊字符或太长，请删掉公钥后面的说明")
		}
		keys = append(keys, ownKey{ID: fp, Print: fp, Kind: strings.ToUpper(strings.TrimPrefix(k.Type(), "ssh-")), Name: name, Line: string(ssh.MarshalAuthorizedKey(k)), Added: time.Now().UnixMilli()})
	}
	if len(keys) == 0 {
		return nil, say("没有找到公钥")
	}
	return keys, nil
}

func (sh *sshService) addKeys(ctx context.Context, text, user string) error {
	if (text == "") == (user == "") {
		return say("请粘贴公钥或填 GitHub 用户名，二选一")
	}
	if user != "" {
		var err error
		text, err = sshGitHub(ctx, user)
		if err != nil {
			return err
		}
	}
	keys, err := sshKeys(text, user)
	if err != nil {
		return err
	}
	count := 0
	err = sh.store.change(func(c *config) error {
		for _, k := range keys {
			if slices.ContainsFunc(c.SSH.Keys, func(old ownKey) bool { return old.Print == k.Print }) {
				continue
			}
			if len(c.SSH.Keys) >= 32 {
				return say("最多保存 32 把公钥")
			}
			c.SSH.Keys = append(c.SSH.Keys, k)
			count++
		}
		if count == 0 {
			return say("这些公钥已经添加过了")
		}
		return nil
	})
	if err == nil {
		sh.log.add(fmt.Sprintf("添加了 %d 把 SSH 公钥", count))
	}
	return err
}

const tempPassAlphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"

func generateTempSSHPassword() (string, string, time.Time, error) {
	var raw [10]byte
	max := big.NewInt(int64(len(tempPassAlphabet)))
	for i := range raw {
		n, err := rand.Int(rand.Reader, max)
		if err != nil {
			return "", "", time.Time{}, err
		}
		raw[i] = tempPassAlphabet[n.Int64()]
	}
	plain := fmt.Sprintf("%s-%s-%s", string(raw[0:4]), string(raw[4:8]), string(raw[8:10]))
	hash, err := bcrypt.GenerateFromPassword([]byte(plain), bcrypt.DefaultCost)
	if err != nil {
		return "", "", time.Time{}, err
	}
	return plain, string(hash), time.Now().Add(30 * time.Minute), nil
}

type usbSSHKey struct {
	File  string `json:"file"`
	Name  string `json:"name"`
	Kind  string `json:"kind"`
	Print string `json:"print"`
	Line  string `json:"line"`
}

func defaultUSBRoots() []string {
	roots := []string{"/mnt/usb", "/media"}
	for _, base := range []string{"/mnt/media", "/media"} {
		if entries, err := os.ReadDir(base); err == nil {
			for _, e := range entries {
				if e.IsDir() {
					roots = append(roots, filepath.Join(base, e.Name()))
				}
			}
		}
	}
	return roots
}

func scanUSBSSHKeys(roots []string) []usbSSHKey {
	seenPrint := map[string]bool{}
	seenDir := map[string]bool{}
	var out []usbSSHKey

	scanFile := func(path string) {
		info, err := os.Lstat(path)
		if err != nil || !info.Mode().IsRegular() || info.Size() == 0 || info.Size() > 65536 {
			return
		}
		data, err := os.ReadFile(path)
		if err != nil {
			return
		}
		keys, err := sshKeys(string(data), "")
		if err != nil {
			return
		}
		for _, k := range keys {
			if seenPrint[k.Print] {
				continue
			}
			seenPrint[k.Print] = true
			out = append(out, usbSSHKey{
				File:  filepath.Base(path),
				Name:  k.Name,
				Kind:  k.Kind,
				Print: k.Print,
				Line:  strings.TrimSpace(k.Line),
			})
			if len(out) >= 32 {
				return
			}
		}
	}

	var walk func(dir string, depth int)
	walk = func(dir string, depth int) {
		if depth > 2 || len(out) >= 32 || seenDir[dir] {
			return
		}
		info, err := os.Lstat(dir)
		if err != nil || !info.IsDir() {
			return
		}
		seenDir[dir] = true
		entries, err := os.ReadDir(dir)
		if err != nil {
			return
		}
		for _, e := range entries {
			if len(out) >= 32 {
				return
			}
			name := e.Name()
			if strings.HasPrefix(name, ".") {
				continue
			}
			full := filepath.Join(dir, name)
			if e.IsDir() {
				if depth < 2 {
					walk(full, depth+1)
				}
				continue
			}
			lower := strings.ToLower(name)
			if strings.HasSuffix(lower, ".pub") || lower == "authorized_keys" || lower == "authorized_keys.txt" {
				scanFile(full)
			}
		}
	}

	for _, r := range roots {
		walk(r, 0)
	}
	return out
}
