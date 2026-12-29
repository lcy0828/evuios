package main

import (
	"encoding/json"
	"net/http/httptest"
	"os"
	"path/filepath"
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

	runRoot := t.TempDir()
	remoteRun := filepath.Join(runRoot, "remote")
	if err := os.MkdirAll(remoteRun, 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("EVUIOS_REMOTE_RUN", remoteRun)
	if err := os.WriteFile(filepath.Join(runRoot, "privacy-summary.json"), []byte(`{"has_passcode":false,"remote_access_enabled":true,"remote_camera":false}`), 0o600); err != nil {
		t.Fatal(err)
	}
	stReq := httptest.NewRequest("GET", "/api/state", nil)
	stReq.Header.Set("X-EvuiOS-Key", "page-key")
	stReq.Header.Set("X-EvuiOS-View", "car")
	stOut := httptest.NewRecorder()
	h.ServeHTTP(stOut, stReq)
	if stOut.Code != 200 {
		t.Fatal(stOut.Code)
	}
	var payload struct {
		Privacy privacySummary `json:"privacy"`
	}
	if err := json.Unmarshal(stOut.Body.Bytes(), &payload); err != nil {
		t.Fatal(err)
	}
	if !payload.Privacy.Known || payload.Privacy.HasPasscode || !payload.Privacy.RemoteAccessEnabled || payload.Privacy.RemoteCamera {
		t.Fatalf("unexpected privacy summary: %+v", payload.Privacy)
	}
	app.journal.mu.Lock()
	if app.journal.later != nil {
		app.journal.later.Stop()
	}
	app.journal.mu.Unlock()
}

func TestRunRootAndTsnetKeyFallback(t *testing.T) {
	root1 := t.TempDir()
	root2 := t.TempDir()
	runtimeDir := filepath.Join(root2, "native", "evui.remote", "run")
	if err := os.MkdirAll(runtimeDir, 0o700); err != nil {
		t.Fatal(err)
	}

	t.Setenv("EVUIOS_RUN_ROOT", "")
	t.Setenv("EVUIOS_RUNTIME_DIR", runtimeDir)
	t.Setenv("EVUIOS_REMOTE_RUN", "")
	if got := runRoot(); got != root2 {
		t.Fatalf("runRoot from EVUIOS_RUNTIME_DIR = %q, want %q", got, root2)
	}
	if err := os.WriteFile(filepath.Join(root2, "tsnet.key"), []byte("ts-secret-2\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if got := readTsnetKey(); got != "ts-secret-2" {
		t.Fatalf("readTsnetKey from runRoot = %q, want ts-secret-2", got)
	}

	t.Setenv("EVUIOS_RUN_ROOT", root1)
	if got := runRoot(); got != root1 {
		t.Fatalf("runRoot from EVUIOS_RUN_ROOT = %q, want %q", got, root1)
	}
	if err := os.WriteFile(filepath.Join(root1, "privacy-summary.json"), []byte(`{"has_passcode":true,"remote_access_enabled":true,"remote_camera":true}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if priv := readPrivacySummary(); !priv.Known || !priv.HasPasscode || !priv.RemoteCamera {
		t.Fatalf("unexpected privacy summary from EVUIOS_RUN_ROOT: %+v", priv)
	}
}
