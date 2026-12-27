package main

import (
	"net/http/httptest"
	"testing"
	"time"
)

func TestPanelState(t *testing.T) {
	for reply, want := range map[string]string{
		"(true, '0')\n":       "off",
		"(true, '3')":         "on",
		"(false, '0')":        "unknown",
		"(true, '<invalid>')": "unknown",
		"(true, '1')":         "unknown",
		"":                    "unknown",
	} {
		if got := panelState(reply); got != want {
			t.Errorf("panelState(%q) = %q, want %q", reply, got, want)
		}
	}
}

func TestScreenOffWaitsWithoutStartingEncoder(t *testing.T) {
	s := newScreen(openStore(t.TempDir()), nil)
	reads := 0
	s.panel.read = func() string { reads++; return "off" }
	request := func() int {
		w := httptest.NewRecorder()
		s.live(w, httptest.NewRequest("GET", "/api/screen/live", nil))
		return w.Code
	}
	if request() != 403 || reads != 0 {
		t.Fatal("screen disabled but read the panel or allowed access")
	}
	if err := s.store.change(func(c *config) error { c.Screen.On = true; return nil }); err != nil {
		t.Fatal(err)
	}
	if s.display() != "off" || request() != 409 || s.active != nil || reads != 1 {
		t.Fatal("screen off but did not share the reading or tried to stream")
	}
	s.panel.at = time.Time{}
	s.panel.read = func() string { return "on" }
	if s.display() != "on" {
		t.Fatal("cached old panel state after screen lit up")
	}
}
