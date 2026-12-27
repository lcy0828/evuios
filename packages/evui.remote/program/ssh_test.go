package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/json"
	"net"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/pkg/sftp"
	"golang.org/x/crypto/ssh"
)

// Only the in-process loopback client can connect. No Wi-Fi or tailnet listener.
func testSSH(t *testing.T) *sshService {
	t.Helper()
	dir := t.TempDir()
	b := new(bell)
	s := openStore(dir)
	j := openJournal(dir, b.ring)
	sh := newSSH(s, j, b)
	t.Cleanup(func() {
		sh.close()
		j.mu.Lock()
		if j.later != nil {
			j.later.Stop()
		}
		j.mu.Unlock()
	})
	if c := s.get(); c.SSH.On || c.SSH.Wifi || c.SSH.Port != 49602 {
		t.Fatal("unexpected defaults")
	}
	if err := s.change(func(c *config) error { c.SSH.On = true; c.Tailscale.On = true; return nil }); err != nil {
		t.Fatal(err)
	}
	sh.syncConfig()
	if sh.host == nil {
		t.Fatal(sh.trouble)
	}
	return sh
}

func connectSSH(t *testing.T, sh *sshService, owner string, free bool, user string, auth ...ssh.AuthMethod) (*ssh.Client, error) {
	t.Helper()
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	local, err := net.DialTimeout("tcp4", ln.Addr().String(), 3*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { local.Close() })
	conn, err := ln.Accept()
	if err != nil {
		t.Fatal(err)
	}
	if conn.RemoteAddr().String() != local.LocalAddr().String() {
		conn.Close()
		t.Fatal("unexpected local peer")
	}
	done := make(chan struct{})
	go func() {
		defer close(done)
		sh.accept(conn, owner, free)
	}()
	local.SetDeadline(time.Now().Add(5 * time.Second))
	cc, channels, requests, err := ssh.NewClientConn(local, ln.Addr().String(), &ssh.ClientConfig{User: user, Auth: auth, HostKeyCallback: ssh.FixedHostKey(sh.host.PublicKey())})
	var c *ssh.Client
	if err == nil {
		c = ssh.NewClient(cc, channels, requests)
	}
	t.Cleanup(func() {
		if c != nil {
			c.Close()
		}
		select {
		case <-done:
		case <-time.After(3 * time.Second):
			t.Error("connection did not close")
		}
	})
	return c, err
}

func TestSSHAccountAndRevocation(t *testing.T) {
	sh := testSSH(t)
	owner := "owner@example.org"
	if _, err := connectSSH(t, sh, "", true, "root"); err == nil {
		t.Fatal("missing owner")
	}
	if _, err := connectSSH(t, sh, owner, true, "other"); err == nil {
		t.Fatal("wrong user")
	}
	if _, err := connectSSH(t, sh, owner, false, "root"); err == nil {
		t.Fatal("no credentials on custom port")
	}
	c, err := connectSSH(t, sh, owner, true, "root")
	if err != nil {
		t.Fatal(err)
	}
	s, err := c.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	out, err := s.Output("printf '%s' ready")
	if err != nil || string(out) != "ready" {
		t.Fatalf("exec %q: %v", out, err)
	}
	term, err := c.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	if err = term.RequestPty("xterm", 24, 80, ssh.TerminalModes{}); err != nil {
		t.Fatal(err)
	}
	out, err = term.Output("printf terminal")
	if err != nil || string(out) != "terminal" {
		t.Fatalf("pty %q: %v", out, err)
	}
	if !sh.hasSessions() {
		t.Fatal("authenticated session not visible")
	}
	resp := httptest.NewRecorder()
	sh.handle(resp, httptest.NewRequest("POST", "/api/ssh", strings.NewReader(`{"free":false}`)))
	if resp.Code != 200 {
		t.Fatal(resp.Body.String())
	}
	if _, err := c.NewSession(); err == nil {
		t.Fatal("still connected after disabling same-owner sign-in")
	}
	if _, err := connectSSH(t, sh, owner, true, "root"); err == nil {
		t.Fatal("same-owner sign-in disabled")
	}
}

func TestSSHCustomPort(t *testing.T) {
	sh := testSSH(t)
	_, private, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	signer, err := ssh.NewSignerFromKey(private)
	if err != nil {
		t.Fatal(err)
	}
	pub := string(ssh.MarshalAuthorizedKey(signer.PublicKey()))
	if err = sh.addKeys(t.Context(), pub, ""); err != nil {
		t.Fatal(err)
	}
	if _, err = sshKeys("no-pty "+pub, ""); err == nil {
		t.Fatal("ignored key restrictions")
	}
	if _, err = connectSSH(t, sh, "owner", false, "root"); err == nil {
		t.Fatal("passwordless custom port")
	}
	client, err := connectSSH(t, sh, "owner", false, "root", ssh.PublicKeys(signer))
	if err != nil {
		t.Fatal(err)
	}
	fs, err := sftp.NewClient(client)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := fs.Getwd(); err != nil {
		t.Fatal(err)
	}
	fs.Close()
	client.Close()
	for _, port := range []int{22, 2222, 49600, 49601, 49603, 65536} {
		if validSSHPort(port) {
			t.Fatalf("reserved %d", port)
		}
	}
	if _, err = sshPassword("12345678"); err == nil {
		t.Fatal("weak password")
	}
	password := rand.Text() + "-A2"
	if err = sh.update(sshSettings{Password: &password}); err != nil {
		t.Fatal(err)
	}
	if _, err = connectSSH(t, sh, "owner", false, "root", ssh.Password(password)); err != nil {
		t.Fatal(err)
	}
	state, _ := json.Marshal(sh.state())
	if strings.Contains(string(state), password) || strings.Contains(string(state), sh.store.get().SSH.Password) || strings.Contains(string(state), strings.TrimSpace(pub)) {
		t.Fatal("secret or raw credentials in UI state")
	}
}
