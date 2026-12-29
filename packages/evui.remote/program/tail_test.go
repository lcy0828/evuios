package main

import (
	"io"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"strings"
	"testing"
	"time"

	"tailscale.com/client/tailscale/apitype"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tailcfg"
)

func TestTailIdentity(t *testing.T) {
	me := &ipnstate.PeerStatus{UserID: 7}
	peer := netip.MustParseAddr("100.64.0.22")
	who := &apitype.WhoIsResponse{
		Node:        &tailcfg.Node{User: 7, Addresses: []netip.Prefix{netip.PrefixFrom(peer, 32)}},
		UserProfile: &tailcfg.UserProfile{ID: 7, LoginName: "owner@example.com"},
	}
	if got := tailIdentity(me, who, peer); got != who.UserProfile.LoginName {
		t.Fatal(got)
	}
	if tailIdentity(me, who, peer.Next()) != "" {
		t.Fatal("routed IP")
	}
	for _, change := range []func(*tailcfg.Node){
		func(n *tailcfg.Node) { n.Hostinfo = (&tailcfg.Hostinfo{ShareeNode: true}).View() },
		func(n *tailcfg.Node) { n.User = 8 }, func(n *tailcfg.Node) { n.Sharer = 2 },
		func(n *tailcfg.Node) { n.Tags = []string{"tag:test"} }, func(n *tailcfg.Node) { n.Expired = true },
	} {
		x := *who.Node
		change(&x)
		if tailIdentity(me, &apitype.WhoIsResponse{Node: &x, UserProfile: who.UserProfile}, peer) != "" {
			t.Fatal("unexpected peer allowed")
		}
	}
	me.Expired = true
	if tailIdentity(me, who, peer) != "" {
		t.Fatal("expired node")
	}
}

func TestTailHostAndPrivacy(t *testing.T) {
	st := &ipnstate.Status{Self: &ipnstate.PeerStatus{DNSName: "car.my.ts.net."}, CertDomains: []string{"car.my.ts.net"}, TailscaleIPs: []netip.Addr{netip.MustParseAddr("100.64.0.8")}}
	for name, want := range map[string]bool{"car": true, "car.my.ts.net": true, "100.64.0.8:80": true, "evil.com": false, "car.my.ts.net.evil.com": false, "localhost": false, "car:49600": false} {
		if tailHost(st, name, false) != want {
			t.Errorf("bad host validation for %q", name)
		}
	}
	if !tailHost(st, "car.my.ts.net", true) || tailHost(st, "car", true) {
		t.Fatal("TLS name")
	}
	var gotKey, gotPeer, gotExtra string
	gate := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Host != "car" || r.URL.RequestURI() != "/app/k/api/live?quality=save" || r.Header.Get("Origin") != "null" || r.Header.Get("Cookie") != "evuios_priv_sess=abc" || r.Header.Get("X-Forwarded-Host") != "" || r.Header.Get("X-Forwarded-For") != "" || r.Header.Get("X-Forwarded-Proto") != "http" {
			t.Error("affected privacy headers")
		}
		gotKey = r.Header.Get("X-EvuiOS-Ts-Key")
		gotPeer = r.Header.Get("X-EvuiOS-Ts-Peer")
		gotExtra = r.Header.Get("X-EvuiOS-Ts-Extra")
		w.WriteHeader(http.StatusUnauthorized)
		io.WriteString(w, "locked")
	}))
	defer gate.Close()
	h := tailProxy(gate.Listener.Addr().String())
	req := httptest.NewRequest("GET", "/app/k/api/live?quality=save", nil)
	req.Host = "car"
	req.Header.Set("Cookie", "evuios_priv_sess=abc")
	req.Header.Set("Origin", "null")
	req.Header.Set("X-Forwarded-Host", "localhost")
	req.Header.Set("X-Forwarded-For", "100.64.0.22")
	req.Header.Set("X-EvuiOS-Ts-Key", "spoofed")
	req.Header.Set("X-EvuiOS-Ts-Peer", "1.2.3.4")
	req.Header.Set("X-EvuiOS-Ts-Extra", "bad")
	w := httptest.NewRecorder()
	h.ServeHTTP(w, req)
	if w.Code != 401 || w.Body.String() != "locked" || gotKey != "" || gotPeer != "" || gotExtra != "" {
		t.Fatal(w.Code, w.Body.String(), gotKey, gotPeer, gotExtra)
	}

	req2 := httptest.NewRequest("GET", "/app/k/api/live?quality=save", nil)
	req2.Host = "car"
	req2.Header.Set("Cookie", "evuios_priv_sess=abc")
	req2.Header.Set("Origin", "null")
	req2.Header.Set("X-EvuiOS-Ts-Key", "spoofed")
	req2.Header.Set("X-EvuiOS-Ts-Extra", "bad")
	w2 := httptest.NewRecorder()
	h.ServeHTTP(w2, withTsProxyAuth(req2, "trusted-key", "100.64.0.22"))
	if w2.Code != 401 || gotKey != "trusted-key" || gotPeer != "100.64.0.22" || gotExtra != "" {
		t.Fatal("trusted ts headers mismatch", gotKey, gotPeer, gotExtra)
	}
}

func TestTailOffAndInput(t *testing.T) {
	s := openStore(t.TempDir())
	b := new(bell)
	tn := newTail(s, openJournal(s.dir, b.ring), b, nil)
	defer tn.close()
	if tn.state()["phase"] != "off" || tn.syncConfig("") != nil || tn.run != nil {
		t.Fatal("not off by default")
	}
	for _, body := range []string{`{"name":"bad/name"}`, `{"control":"http://example.org"}`, `{"control":"https://user:pass@example.org"}`, `{"key":"secret"}`} {
		if err := tn.configure(httptest.NewRequest("POST", "/api/tailscale", strings.NewReader(body))); err == nil {
			t.Fatal("accepted bad settings")
		}
	}
	for _, ip := range []string{"100.64.0.3", "::1", "::ffff:127.0.0.1", "192.168.0.8", "169.254.169.254", "fd7a:115c:a1e0::1"} {
		if publicRelay(netip.MustParseAddr(ip)) {
			t.Fatal("non-public relay", ip)
		}
	}
	rows := qrRows("https://example.org/signin")
	if len(rows) == 0 || len(rows) != len(rows[0]) {
		t.Fatal("QR geometry")
	}

	tn.run = &tailRun{
		t: tn,
		view: map[string]any{
			"account": "owner@example.com",
			"peers":   []map[string]any{{"name": "home-nas", "active": true}},
		},
	}
	if got := tn.viewerName(httptest.NewRequest("GET", "/api/screen/live", nil)); got != "远程设备" {
		t.Fatalf("non-Tailscale viewer misattributed to %q", got)
	}
	loopReq := httptest.NewRequest("GET", "/api/screen/live", nil)
	loopReq.Header.Set("X-EvuiOS-Peer", "127.0.0.1")
	if got := tn.viewerName(loopReq); got != "远程设备" {
		t.Fatalf("loopback tunnel viewer misattributed to %q", got)
	}
	tn.rememberViewer("owner-iphone")
	if got := tn.viewerName(httptest.NewRequest("GET", "/api/screen/live", nil)); got != "owner-iphone" {
		t.Fatalf("recent Tailscale screen viewer = %q, want owner-iphone", got)
	}
	tn.lastViewerAt = time.Now().Add(-20 * time.Second)
	if got := tn.viewerName(httptest.NewRequest("GET", "/api/screen/live", nil)); got != "远程设备" {
		t.Fatalf("expired Tailscale viewer = %q, want 远程设备", got)
	}
	tn.run = nil
}
