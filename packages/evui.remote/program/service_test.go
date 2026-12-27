package main

import (
	"net/http/httptest"
	"strings"
	"testing"
)

func TestRemoteSettingsStayInCar(t *testing.T) {
	app, err := startRemote(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer app.close()
	h := pageHandler("page-key", app)
	req := func(key, view, path string) int {
		r := httptest.NewRequest("POST", path, strings.NewReader(`{"on":true}`))
		r.Header.Set("X-EvuiOS-Key", key)
		r.Header.Set("X-EvuiOS-View", view)
		out := httptest.NewRecorder()
		h.ServeHTTP(out, r)
		return out.Code
	}
	for _, path := range []string{"/api/screen", "/api/tailscale", "/api/ssh", "/api/ssh/keys", "/api/ssh/end", "/api/tailscale/logout"} {
		if req("page-key", "remote", path) != 403 || req("wrong-key", "car", path) != 403 || req("page-key", "", path) != 403 {
			t.Errorf("missing or remote authority accepted at %s", path)
		}
	}
	if c := app.screen.store.get(); c.Screen.On || c.Tailscale.On || c.SSH.On || c.SSH.Wifi {
		t.Fatal("unexpected network or screen access")
	}
	if req("page-key", "car", "/api/screen") != 200 || !app.screen.store.get().Screen.On {
		t.Fatal("owner could not enable screen viewing")
	}
	app.journal.mu.Lock()
	if app.journal.later != nil {
		app.journal.later.Stop()
	}
	app.journal.mu.Unlock()
}
