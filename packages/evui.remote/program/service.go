package main

import (
	"encoding/json"
	"errors"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

type privacySummary struct {
	Known               bool `json:"known"`
	HasPasscode         bool `json:"has_passcode"`
	RemoteAccessEnabled bool `json:"remote_access_enabled"`
	RemoteCamera        bool `json:"remote_camera"`
}

func runRoot() string {
	if r := strings.TrimSpace(os.Getenv("EVUIOS_RUN_ROOT")); r != "" {
		return filepath.Clean(r)
	}
	if rd := strings.TrimSpace(os.Getenv("EVUIOS_RUNTIME_DIR")); rd != "" {
		clean := filepath.Clean(rd)
		if strings.HasSuffix(clean, "/native/evui.remote/run") {
			return filepath.Dir(filepath.Dir(filepath.Dir(clean)))
		}
	}
	if os.Getenv("EVUIOS_REMOTE_RUN") != "" {
		return filepath.Dir(filepath.Clean(base()))
	}
	return "/run/evuios"
}

func readPrivacySummary() privacySummary {
	candidates := []string{
		filepath.Join(runRoot(), "privacy-summary.json"),
		"/run/evuios/privacy-summary.json",
	}
	for _, p := range candidates {
		b, err := os.ReadFile(p)
		if err != nil {
			continue
		}
		var raw struct {
			HasPasscode         bool `json:"has_passcode"`
			RemoteAccessEnabled bool `json:"remote_access_enabled"`
			RemoteCamera        bool `json:"remote_camera"`
		}
		if json.Unmarshal(b, &raw) == nil {
			return privacySummary{
				Known:               true,
				HasPasscode:         raw.HasPasscode,
				RemoteAccessEnabled: raw.RemoteAccessEnabled,
				RemoteCamera:        raw.RemoteCamera,
			}
		}
	}
	return privacySummary{Known: false}
}

type remoteService struct {
	updates *bell
	journal *journal
	tail    *tailNet
	ssh     *sshService
	screen  *screenService
	changes sync.Mutex
}

func startRemote(dir string) (*remoteService, error) {
	if !strings.HasPrefix(dir, "/") {
		return nil, errors.New("缺少应用的数据目录")
	}
	if err := os.MkdirAll(dir, 0700); err != nil {
		return nil, err
	}
	if err := os.Chmod(dir, 0700); err != nil {
		return nil, err
	}
	b := new(bell)
	s := openStore(dir)
	j := openJournal(dir, b.ring)
	sh := newSSH(s, j, b)
	sh.syncConfig()
	t := newTail(s, j, b, sh.accept)
	if err := t.syncConfig(""); err != nil {
		sh.close()
		return nil, err
	}
	sc := newScreen(s, j)
	sc.who = t.viewerName
	return &remoteService{updates: b, journal: j, tail: t, ssh: sh, screen: sc}, nil
}

func (a *remoteService) close() {
	a.screen.stop()
	a.ssh.close()
	a.tail.close()
	a.journal.save()
}

func (a *remoteService) state(car bool, display string) map[string]any {
	t := a.tail.state()
	// 一次性登录地址只给车机本地。远程解锁不等于可以变更 SSH 凭据。
	if !car {
		delete(t, "login")
	}
	return map[string]any{
		"version":   version,
		"now":       time.Now().UnixMilli(),
		"privacy":   readPrivacySummary(),
		"tailscale": t,
		"screen":    a.screen.state(display),
		"ssh":       a.ssh.state(),
		"log":       a.journal.view(),
	}
}

func (a *remoteService) subscribe(w http.ResponseWriter, r *http.Request, car bool) {
	w.Header().Set("Content-Type", "application/x-ndjson")
	enc := json.NewEncoder(w)
	ctl := http.NewResponseController(w)
	check := time.NewTicker(2 * time.Second)
	defer check.Stop()
	heartbeat := time.NewTimer(20 * time.Second)
	defer heartbeat.Stop()
	for {
		changed := a.updates.wait()
		display := a.screen.display()
		priv := readPrivacySummary()
		_ = ctl.SetWriteDeadline(time.Now().Add(25 * time.Second))
		if enc.Encode(a.state(car, display)) != nil || ctl.Flush() != nil {
			return
		}
		heartbeat.Reset(20 * time.Second)
	wait:
		for {
			select {
			case <-r.Context().Done():
				return
			case <-changed:
				break wait
			case <-heartbeat.C:
				break wait
			case <-check.C:
				if a.screen.display() != display || readPrivacySummary() != priv {
					break wait
				}
			}
		}
	}
}

// 仅来自系统审核过的应用页面。X-EvuiOS-View 由网关写入，不能由浏览器指定。
func (a *remoteService) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	where := r.Header.Get("X-EvuiOS-View")
	car := where == "car"
	if !car && where != "remote" {
		refuse(w, 403, say("请从 EvuiOS 的远程页面打开"))
		return
	}
	p := r.URL.Path
	switch r.Method {
	case "GET":
		switch p {
		case "/api/state":
			answer(w, a.state(car, a.screen.display()))
		case "/api/live":
			a.subscribe(w, r, car)
		case "/api/qr":
			text := r.URL.Query().Get("text")
			if !car || len(text) > 1024 || text == "" {
				refuse(w, 400, say("二维码内容无效"))
				return
			}
			answer(w, map[string]any{"qr": qrRows(text)})
		case "/api/screen/live":
			if car {
				refuse(w, 403, say("请在手机或电脑上看车机屏幕"))
				return
			}
			a.screen.live(w, r)
		default:
			http.NotFound(w, r)
		}
	case "POST":
		if !car && p != "/api/tailscale/check" && p != "/api/tailscale/ping" && p != "/api/relay/try" {
			refuse(w, 403, say("请在车机屏幕上修改远程设置"))
			return
		}
		r.Body = http.MaxBytesReader(w, r.Body, 64<<10)
		a.changes.Lock()
		defer a.changes.Unlock()
		switch {
		case p == "/api/screen":
			a.screen.configure(w, r)
		case p == "/api/ssh" || strings.HasPrefix(p, "/api/ssh/"):
			a.ssh.handle(w, r)
			if err := a.tail.syncConfig(""); err != nil {
				log.Print("更新端口失败")
			}
		case p == "/api/tailscale" || strings.HasPrefix(p, "/api/tailscale/") || p == "/api/relay/try":
			a.tail.handle(w, r)
			a.ssh.syncConfig()
		default:
			http.NotFound(w, r)
		}
		a.updates.ring()
	default:
		refuse(w, 405, say("没有这个操作"))
	}
}
