// EvuiOS's own userspace node. No TUN device, routes or host firewall rules.
package main

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"maps"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"sync"
	"time"

	"rsc.io/qr"
	"tailscale.com/client/local"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tailcfg"
	"tailscale.com/tsnet"
	"tailscale.com/types/logger"
)

type tailNet struct {
	s            *store
	j            *journal
	b            *bell
	accept       func(net.Conn, string, bool)
	mu           sync.Mutex
	run          *tailRun
	serial       sync.Mutex // never start two nodes with the same state or UDP port
	workers      sync.WaitGroup
	closed       bool
	lastViewer   string
	lastViewerAt time.Time
}

type tailRun struct {
	t      *tailNet
	ctx    context.Context
	cancel context.CancelFunc
	wake   chan struct{}
	cfg    config
	// Published under t.mu. Once installed, a view is never mutated.
	lc   *local.Client
	view map[string]any
	// Owned by loop.
	srv       *tsnet.Server
	listeners map[int]net.Listener
	last      map[string]tailLatency
	report    tailReport
}
type tailLatency struct {
	at  time.Time
	way string
	ms  int
}

func newTail(s *store, j *journal, b *bell, accept func(net.Conn, string, bool)) *tailNet {
	return &tailNet{s: s, j: j, b: b, accept: accept}
}

func (t *tailNet) rememberViewer(name string) {
	if name == "" {
		return
	}
	t.mu.Lock()
	t.lastViewer = name
	t.lastViewerAt = time.Now()
	t.mu.Unlock()
}

func (t *tailNet) viewerName(req *http.Request) string {
	for _, h := range []string{"X-EvuiOS-Peer", "X-EvuiOS-Ts-Peer"} {
		val := strings.TrimSpace(req.Header.Get(h))
		if val == "" {
			continue
		}
		ip, err := netip.ParseAddr(strings.Trim(val, "[]"))
		if err != nil {
			return val
		}
		if ip.IsLoopback() {
			continue
		}
		t.mu.Lock()
		r := t.run
		var lc *local.Client
		if r != nil && r.ctx != nil && r.ctx.Err() == nil {
			lc = r.lc
		}
		t.mu.Unlock()
		if lc != nil {
			ctx, cancel := context.WithTimeout(req.Context(), time.Second)
			who, e := lc.WhoIs(ctx, ip.Unmap().String())
			cancel()
			if e == nil {
				if name := tailPeerName(who); name != "" {
					return name
				}
			}
		}
		return ip.Unmap().String()
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.lastViewer != "" && time.Since(t.lastViewerAt) < 15*time.Second {
		return t.lastViewer
	}
	return "远程设备"
}

func (t *tailNet) syncConfig(authKey string) error {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.closed {
		return net.ErrClosed
	}
	c := t.s.get()
	if r := t.run; r != nil {
		if r.cfg.Tailscale == c.Tailscale && authKey == "" && r.ctx.Err() == nil {
			select {
			case r.wake <- struct{}{}:
			default:
			}
			return nil
		}
		r.cancel()
		t.run = nil
	}
	if c.Tailscale.On {
		ctx, cancel := context.WithCancel(context.Background())
		r := &tailRun{t: t, ctx: ctx, cancel: cancel, wake: make(chan struct{}, 1), cfg: config{Tailscale: c.Tailscale},
			listeners: make(map[int]net.Listener), last: make(map[string]tailLatency)}
		t.run = r
		t.workers.Go(func() { r.loop(authKey) })
	}
	t.b.ring()
	return nil
}

func (t *tailNet) close() {
	t.mu.Lock()
	t.closed = true
	if t.run != nil {
		if t.run.cancel != nil {
			t.run.cancel()
		}
		t.run = nil
	}
	t.mu.Unlock()
	t.workers.Wait()
}

func (t *tailNet) state() map[string]any {
	t.mu.Lock()
	defer t.mu.Unlock()
	c := t.s.get().Tailscale
	v := map[string]any{"phase": "off", "on": c.On, "name": c.Name, "peers": []any{}, "relays": []any{}}
	if c.Control != "" {
		v["control"] = c.Control
	}
	if c.On {
		v["phase"] = "starting"
		if t.run != nil {
			maps.Copy(v, t.run.view)
		}
	}
	return v
}

func (r *tailRun) publish(v map[string]any) {
	r.t.mu.Lock()
	changed := !reflect.DeepEqual(r.view, v)
	r.view = v
	r.t.mu.Unlock()
	if changed {
		r.t.b.ring()
	}
}

func (r *tailRun) fail(msg string) {
	r.publish(map[string]any{"phase": "error", "error": msg})
	r.cancel()
}

func (r *tailRun) loop(key string) {
	r.t.serial.Lock()
	defer r.t.serial.Unlock()
	defer r.cancel()
	if r.ctx.Err() != nil {
		return
	}
	c := r.cfg.Tailscale
	// Separate machine keys by control server. A switch must never send the
	// old server's credentials to the new server.
	dir := filepath.Join(r.t.s.dir, fmt.Sprintf("tail-%x", sha256.Sum256([]byte(c.Control))))
	if os.MkdirAll(dir, 0700) != nil {
		r.fail("没法保存登录信息")
		return
	}
	r.srv = &tsnet.Server{Dir: dir, Hostname: c.Name, ControlURL: c.Control, AuthKey: key, Port: peerPort, UserLogf: logger.Discard, Logf: logger.Discard}
	lc, err := r.srv.LocalClient()
	if err != nil {
		r.fail("Tailscale 启动失败，请检查存储空间和网络，再试一次")
		return
	}
	defer r.srv.Close()
	r.t.mu.Lock()
	r.lc = lc
	r.t.mu.Unlock()
	started := time.Now()
	var connected bool
	var loginURL string
	var loginRows []string
	for r.ctx.Err() == nil {
		ctx, cancel := context.WithTimeout(r.ctx, 3*time.Second)
		st, err := lc.Status(ctx)
		cancel()
		if err != nil {
			if r.ctx.Err() == nil {
				r.fail("读不到 Tailscale 的状态，请再试一次")
			}
			return
		}
		v := map[string]any{"phase": "starting"}
		interval := time.Second
		switch {
		case st.AuthURL != "":
			u, err := url.Parse(st.AuthURL)
			if loginURL != st.AuthURL {
				loginURL = st.AuthURL
				loginRows = qrRows(st.AuthURL)
			}
			if err != nil || u.Scheme != "https" || u.Host == "" || u.User != nil || len(loginRows) == 0 {
				r.fail("登录网址无效，请检查控制服务器")
				return
			}
			v["phase"] = "login"
			v["login"] = map[string]any{"url": u.String(), "qr": loginRows}
		case st.BackendState == "NeedsMachineAuth":
			v["phase"] = "approve"
		case st.BackendState == "Running" && st.Self != nil:
			loginURL, loginRows = "", nil
			if !tailOwner(st.Self) {
				// Leave LocalAPI available for logout, but never open any service.
				v["phase"] = "error"
				v["error"] = "请退出账号，再用个人账号或未打标签的密钥登录"
				interval = 5 * time.Second
				break
			}
			if !connected {
				r.t.j.add("Tailscale 已连接")
				connected = true
			}
			if err := r.online(st, v); err != nil {
				r.fail("远程端口启动失败，请检查端口设置")
				return
			}
			interval = 5 * time.Second
		case time.Since(started) > time.Minute:
			v["phase"] = "error"
			v["error"] = "暂时连不上，请检查网络或登录密钥。网络恢复后会自动再试"
			interval = 5 * time.Second
		}
		if v["phase"] != "on" {
			connected = false
			for p, l := range r.listeners {
				l.Close()
				delete(r.listeners, p)
			}
		}
		r.publish(v)
		select {
		case <-r.ctx.Done():
			return
		case <-r.wake:
		case <-time.After(interval):
		}
	}
}

func tailOwner(self *ipnstate.PeerStatus) bool {
	return self != nil && !self.UserID.IsZero() && (self.Tags == nil || self.Tags.Len() == 0) && !self.Expired && (self.KeyExpiry == nil || self.KeyExpiry.IsZero() || time.Now().Before(*self.KeyExpiry))
}

func myPeer(self, p *ipnstate.PeerStatus) bool {
	return tailOwner(self) && tailOwner(p) && p.UserID == self.UserID && !p.ShareeNode && p.AltSharerUserID.IsZero() && len(p.TailscaleIPs) > 0
}

func (r *tailRun) online(st *ipnstate.Status, v map[string]any) error {
	me := st.Self
	domain := strings.TrimSuffix(me.DNSName, ".")
	host, _, _ := strings.Cut(domain, ".")
	if host == "" || st.CurrentTailnet == nil || !st.CurrentTailnet.MagicDNSEnabled {
		host = ""
	}
	for _, ip := range st.TailscaleIPs {
		if ip.Is4() {
			v["ip4"] = ip.String()
			if host == "" {
				host = ip.String()
			}
		} else {
			v["ip6"] = ip.String()
		}
	}
	if host == "" && v["ip6"] != nil {
		host = "[" + v["ip6"].(string) + "]"
	}
	if host == "" {
		return nil
	}
	v["phase"] = "on"
	v["host"], v["domain"], v["account"] = host, domain, st.User[me.UserID].LoginName
	v["url"] = "http://" + host + "/"
	if me.KeyExpiry != nil && !me.KeyExpiry.IsZero() {
		v["expires"] = millis(*me.KeyExpiry)
	}
	if err := r.listen(st, v); err != nil {
		return err
	}
	r.relayState(st, v)
	var peers []*ipnstate.PeerStatus
	for _, p := range st.Peer {
		if myPeer(me, p) {
			peers = append(peers, p)
		}
	}
	slices.SortFunc(peers, func(a, b *ipnstate.PeerStatus) int { return strings.Compare(a.HostName, b.HostName) })
	list := make([]map[string]any, 0, len(peers))
	// Give all automatic peer measurements together a one-second budget.
	pingCtx, finish := context.WithTimeout(r.ctx, time.Second)
	defer finish()
	for _, p := range peers {
		id := string(p.ID)
		row := map[string]any{"id": id, "name": p.HostName, "os": p.OS, "mine": true, "online": p.Online, "active": p.Active, "seen": millis(p.LastSeen)}
		if p.Active && p.Online {
			way := ""
			switch {
			case p.CurAddr != "":
				way = "direct"
			case p.PeerRelay != "":
				way = "peer_relay"
			case p.Relay != "":
				way = "relay"
			}
			if way != "" {
				row["way"] = way
			}
			if way == "relay" {
				row["via"] = p.Relay
			}
			// Keep the device list passive when idle. Only time an established peer.
			if prev := r.last[id]; pingCtx.Err() == nil && (prev.way != way || time.Since(prev.at) > 30*time.Second) {
				m, err := tailPing(pingCtx, r.lc, p)
				r.last[id] = tailLatency{at: time.Now(), way: way}
				if err == nil {
					r.last[id] = tailLatency{time.Now(), m["way"].(string), m["ms"].(int)}
				}
			}
			if ping := r.last[id]; ping.ms > 0 && ping.way == way && time.Since(ping.at) < time.Minute {
				row["ms"] = ping.ms
			}
		} else {
			delete(r.last, id)
		}
		list = append(list, row)
	}
	v["peers"] = list
	return nil
}

func tailPing(ctx context.Context, lc *local.Client, p *ipnstate.PeerStatus) (map[string]any, error) {
	result, err := lc.Ping(ctx, p.TailscaleIPs[0], tailcfg.PingDisco)
	if err != nil || result == nil || result.Err != "" {
		return nil, say("设备没有回应")
	}
	v := map[string]any{"ms": max(1, int(result.LatencySeconds*1000+0.5))}
	switch {
	case result.PeerRelay != "":
		v["way"] = "peer_relay"
	case result.Endpoint != "":
		v["way"] = "direct"
	case result.DERPRegionID != 0:
		v["way"] = "relay"
		v["via"] = result.DERPRegionCode
	default:
		return nil, say("没有读到连接方式")
	}
	return v, nil
}

func qrRows(text string) []string {
	if len(text) > 1200 {
		return nil
	}
	code, err := qr.Encode(text, qr.M)
	if err != nil {
		return nil
	}
	rows := make([]string, code.Size)
	for y := range rows {
		line := make([]byte, code.Size)
		for x := range line {
			line[x] = '0'
			if code.Black(x, y) {
				line[x] = '1'
			}
		}
		rows[y] = string(line)
	}
	return rows
}

var tailName = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]{0,38}[a-z0-9])?$`)

func (t *tailNet) configure(req *http.Request) error {
	var d struct {
		On      *bool
		Name    *string
		Control json.RawMessage
		Key     string
	}
	if json.NewDecoder(req.Body).Decode(&d) != nil {
		return say("设置格式不对")
	}
	if d.Name != nil && !tailName.MatchString(*d.Name) {
		return say("名字用小写字母、数字和中间的减号，最多 40 个字符")
	}
	var control string
	if d.Control != nil {
		if json.Unmarshal(d.Control, &control) != nil {
			return say("控制服务器网址不对")
		}
		control = strings.TrimRight(strings.TrimSpace(control), "/")
		if control != "" {
			u, err := url.Parse(control)
			if err != nil || u.Scheme != "https" || u.Hostname() == "" || u.User != nil || u.Fragment != "" || u.RawQuery != "" || len(control) > 512 {
				return say("请填写 HTTPS 控制服务器地址")
			}
		}
	}
	if d.Key != "" && (!strings.HasPrefix(d.Key, "tskey-auth-") || len(d.Key) > 512 || d.Control != nil) {
		return say("请单独填写以 tskey-auth- 开头的登录密钥")
	}
	was := t.s.get().Tailscale
	if err := t.s.change(func(c *config) error {
		if d.On != nil {
			c.Tailscale.On = *d.On
		}
		if d.Name != nil {
			c.Tailscale.Name = *d.Name
		}
		if d.Control != nil {
			c.Tailscale.Control = control
		}
		return nil
	}); err != nil {
		return err
	}
	if err := t.syncConfig(d.Key); err != nil {
		return err
	}
	if d.On != nil && *d.On && was == t.s.get().Tailscale && d.Key == "" {
		t.mu.Lock()
		var lc *local.Client
		if r := t.run; r != nil && r.view["phase"] == "on" {
			lc = r.lc
		}
		t.mu.Unlock()
		if lc != nil {
			ctx, cancel := context.WithTimeout(req.Context(), 3*time.Second)
			defer cancel()
			if lc.StartLoginInteractive(ctx) != nil {
				return say("无法续期，请稍后重试")
			}
		}
	}
	if was != t.s.get().Tailscale {
		t.j.add("更改了 Tailscale 设置")
	}
	return nil
}

func (t *tailNet) handle(w http.ResponseWriter, req *http.Request) {
	if req.Method != http.MethodPost {
		refuse(w, 405, say("请使用 POST"))
		return
	}
	var value any = map[string]bool{"ok": true}
	var err error
	ctx, cancel := context.WithTimeout(req.Context(), 8*time.Second)
	defer cancel()
	t.mu.Lock()
	r := t.run
	var lc *local.Client
	if r != nil && r.ctx.Err() == nil {
		lc = r.lc
	}
	t.mu.Unlock()
	switch {
	case req.URL.Path == "/api/tailscale":
		err = t.configure(req)
	case req.URL.Path == "/api/relay/try":
		value, err = tryRelay(ctx, req)
	case lc == nil:
		err = say("请先连上 Tailscale")
	case req.URL.Path == "/api/tailscale/logout":
		if lc.Logout(ctx) != nil {
			err = say("退出未完成，请检查网络后再试")
			break
		}
		if err = t.s.change(func(c *config) error { c.Tailscale.On = false; return nil }); err == nil {
			err = t.syncConfig("")
			t.j.add("退出了 Tailscale 账号")
		}
	case req.URL.Path == "/api/tailscale/check":
		err = r.check(ctx, lc)
	case req.URL.Path == "/api/tailscale/ping":
		var arg struct{ ID string }
		if json.NewDecoder(req.Body).Decode(&arg) != nil || arg.ID == "" {
			err = say("请先选定设备")
			break
		}
		st, e := lc.Status(ctx)
		err = say("没有找到自己的这台设备")
		if e == nil {
			for _, p := range st.Peer {
				if string(p.ID) == arg.ID && myPeer(st.Self, p) {
					value, err = tailPing(ctx, lc, p)
					break
				}
			}
		}
	default:
		refuse(w, 404, say("没有这个操作"))
		return
	}
	if err != nil {
		refuse(w, 400, err)
		return
	}
	answer(w, value)
}
