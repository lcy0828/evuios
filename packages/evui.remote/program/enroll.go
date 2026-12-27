package main

import (
	"encoding/json"
	"io"
	"net/http"
	"net/url"
	"time"
)

// Only the system's single-use, SSH-authorized setup can reach this handler.
// It is on the private channel socket, outside the page's /api/ namespace.
func (a *remoteService) enroll(w http.ResponseWriter, r *http.Request) {
	if r.Header.Get("X-EvuiOS-Setup") != "1" || r.Header.Get("X-EvuiOS-View") != "" {
		refuse(w, 403, say("请从系统设置打开"))
		return
	}
	var req struct{ Connect, Screen bool }
	d := json.NewDecoder(http.MaxBytesReader(w, r.Body, 512))
	d.DisallowUnknownFields()
	if d.Decode(&req) != nil || d.Decode(new(any)) != io.EOF || !(req.Connect || req.Screen) {
		refuse(w, 400, say("请选择要打开的功能"))
		return
	}
	a.changes.Lock()
	err := a.tail.s.change(func(c *config) error {
		if req.Connect {
			// Never enroll another network with SSH already active, and never
			// disclose an arbitrary control server's login link to a web page.
			if c.SSH.On || c.Tailscale.Control != "" {
				return say("已有 SSH 或自定义控制服务器，请在车机上登录")
			}
			c.Tailscale.On = true
		}
		if req.Screen {
			c.Screen.On = true
		}
		return nil
	})
	if err != nil {
		a.changes.Unlock()
		refuse(w, 400, err)
		return
	}
	if req.Screen {
		a.journal.add("车主通过一次性设置允许远程看屏幕")
	}
	if !req.Connect {
		a.changes.Unlock()
		answer(w, map[string]string{"phase": "saved"})
		return
	}
	a.journal.add("车主通过一次性设置请求连接 Tailscale")
	err = a.tail.syncConfig("")
	a.changes.Unlock()
	if err != nil {
		refuse(w, 503, say("远程服务正在重启"))
		return
	}
	// Don't block a local owner from turning a service off while waiting for login.
	timer := time.NewTimer(15 * time.Second)
	defer timer.Stop()
	for {
		changed := a.updates.wait()
		t := a.tail.state()
		phase, _ := t["phase"].(string)
		if t["control"] != nil || a.tail.s.get().SSH.On {
			refuse(w, 409, say("车机设置已更改，请重新检查"))
			return
		}
		if phase != "starting" {
			result := map[string]any{"phase": phase}
			if phase == "login" {
				login, _ := t["login"].(map[string]any)
				link, _ := login["url"].(string)
				u, err := url.Parse(link)
				if err != nil || u.Scheme != "https" || u.Host != "login.tailscale.com" || u.User != nil {
					refuse(w, 400, say("请在车机上核对登录地址"))
					return
				}
				result["login"] = link
			}
			answer(w, result)
			return
		}
		select {
		case <-r.Context().Done():
			return
		case <-changed:
		case <-timer.C:
			answer(w, map[string]string{"phase": "starting"})
			return
		}
	}
}
