package main

import (
	"io"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"strings"
	"testing"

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
	gate := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Host != "car" || r.URL.RequestURI() != "/app/k/api/live?quality=save" || r.Header.Get("Origin") != "null" || r.Header.Get("Cookie") != "evuios_priv_sess=abc" || r.Header.Get("X-Forwarded-Host") != "" || r.Header.Get("X-Forwarded-For") != "" || r.Header.Get("X-Forwarded-Proto") != "http" {
			t.Error("affected privacy headers")
		}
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
	w := httptest.NewRecorder()
	h.ServeHTTP(w, req)
	if w.Code != 401 || w.Body.String() != "locked" {
		t.Fatal(w.Code, w.Body.String())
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
}
