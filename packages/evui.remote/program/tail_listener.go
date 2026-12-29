package main

import (
	"context"
	"crypto/tls"
	"errors"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/netip"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	"tailscale.com/client/tailscale/apitype"
	"tailscale.com/ipn/ipnstate"
)

// Check the encrypted connection, never the request headers. Nodes whose
// addresses are reachable through a subnet router aren't the owner either.
func tailIdentity(self *ipnstate.PeerStatus, who *apitype.WhoIsResponse, ip netip.Addr) string {
	if !tailOwner(self) || who == nil || who.Node == nil || who.UserProfile == nil || !ip.IsValid() {
		return ""
	}
	n := who.Node
	if n.User != self.UserID || who.UserProfile.ID != self.UserID || !n.Sharer.IsZero() ||
		n.IsJailed || n.IsTagged() || (n.Hostinfo.Valid() && n.Hostinfo.ShareeNode()) ||
		n.Expired || (!n.KeyExpiry.IsZero() && !n.KeyExpiry.After(time.Now())) ||
		!slices.Contains(n.Addresses, netip.PrefixFrom(ip, ip.BitLen())) {
		return ""
	}
	return who.UserProfile.LoginName
}

func tailPeerName(who *apitype.WhoIsResponse) string {
	if who == nil {
		return ""
	}
	if n := who.Node; n != nil {
		if n.Hostinfo.Valid() && n.Hostinfo.Hostname() != "" {
			return n.Hostinfo.Hostname()
		}
		if n.ComputedName != "" {
			return n.ComputedName
		}
		if name := strings.TrimSuffix(n.Name, "."); name != "" {
			return strings.SplitN(name, ".", 2)[0]
		}
	}
	if u := who.UserProfile; u != nil {
		if u.DisplayName != "" {
			return u.DisplayName
		}
		return u.LoginName
	}
	return ""
}

func (r *tailRun) ownerPeer(addr string) (string, string, *ipnstate.Status) {
	peer, err := netip.ParseAddrPort(addr)
	if err != nil {
		return "", "", nil
	}
	ctx, cancel := context.WithTimeout(r.ctx, 3*time.Second)
	defer cancel()
	st, err := r.lc.StatusWithoutPeers(ctx)
	if err != nil || st.BackendState != "Running" {
		return "", "", nil
	}
	who, err := r.lc.WhoIs(ctx, addr)
	if err != nil {
		return "", "", nil
	}
	owner := tailIdentity(st.Self, who, peer.Addr().Unmap())
	if owner == "" {
		return "", "", nil
	}
	name := tailPeerName(who)
	if name == "" {
		name = owner
	}
	return owner, name, st
}

func (r *tailRun) owner(addr string) (string, *ipnstate.Status) {
	owner, _, st := r.ownerPeer(addr)
	return owner, st
}

// The gateway accepts remote frames under /app/<opaque-key>/, so paths,
// Origin, Host, cookies and upgrades must survive the proxy unchanged.
func tailHost(st *ipnstate.Status, host string, secure bool) bool {
	if name, port, err := net.SplitHostPort(host); err == nil {
		if (secure && port != "443") || (!secure && port != "80") {
			return false
		}
		host = name
	}
	domain := strings.TrimSuffix(st.Self.DNSName, ".")
	if secure {
		return slices.Contains(st.CertDomains, strings.ToLower(host))
	}
	if domain != "" && (strings.EqualFold(host, domain) || strings.EqualFold(host, strings.SplitN(domain, ".", 2)[0])) {
		return true
	}
	ip, err := netip.ParseAddr(strings.Trim(host, "[]"))
	return err == nil && slices.Contains(st.TailscaleIPs, ip)
}

func (r *tailRun) listen(st *ipnstate.Status, v map[string]any) error {
	cfg := r.t.s.get()
	want := map[int]bool{80: true}
	if len(st.CertDomains) > 0 && st.CurrentTailnet != nil && st.CurrentTailnet.MagicDNSEnabled {
		v["https"] = "https://" + st.CertDomains[0] + "/"
		want[443] = true
	}
	if cfg.SSH.On {
		if cfg.SSH.Free {
			want[22] = true
		}
		if sshCredentials(cfg) && validSSHPort(cfg.SSH.Port) {
			want[cfg.SSH.Port] = true
		}
	}
	for p, ln := range r.listeners {
		if !want[p] {
			ln.Close()
			delete(r.listeners, p)
		}
	}
	for p := range want {
		if r.listeners[p] != nil {
			continue
		}
		ln, err := r.srv.Listen("tcp", ":"+strconv.Itoa(p))
		if err != nil {
			return err
		}
		r.listeners[p] = ln
		switch p {
		case 80, 443:
			go r.web(ln, p == 443)
		default:
			go r.shell(ln, p == 22)
		}
	}
	return nil
}

func (r *tailRun) shell(ln net.Listener, free bool) {
	// Closing the listener on logout, reauth, or a port change also revokes
	// all accepted sessions from this generation of the listener.
	ctx, cancel := context.WithCancel(r.ctx)
	defer cancel()
	for {
		conn, err := ln.Accept()
		if err != nil {
			return
		}
		go func() {
			defer conn.Close()
			stop := context.AfterFunc(ctx, func() { conn.Close() })
			defer stop()
			if name, _ := r.owner(conn.RemoteAddr().String()); name != "" && ctx.Err() == nil {
				r.t.accept(conn, name, free)
			}
		}()
	}
}

type tsProxyAuth struct {
	key  string
	peer string
}

type tsProxyAuthKey struct{}

func withTsProxyAuth(req *http.Request, key, peer string) *http.Request {
	return req.WithContext(context.WithValue(req.Context(), tsProxyAuthKey{}, tsProxyAuth{key: key, peer: peer}))
}

func tailProxy(addr string) *httputil.ReverseProxy {
	return &httputil.ReverseProxy{
		Rewrite: func(p *httputil.ProxyRequest) {
			p.Out.URL.Scheme = "http"
			p.Out.URL.Host = addr
			p.Out.Host = p.In.Host
			p.Out.Header.Del("X-Real-IP")
			for k := range p.Out.Header {
				if strings.HasPrefix(strings.ToLower(k), "x-evuios-ts-") {
					delete(p.Out.Header, k)
				}
			}
			p.Out.Header.Set("X-Forwarded-Proto", "http")
			if p.In.TLS != nil {
				p.Out.Header.Set("X-Forwarded-Proto", "https")
			}
			if auth, ok := p.In.Context().Value(tsProxyAuthKey{}).(tsProxyAuth); ok {
				if auth.key != "" {
					p.Out.Header.Set("X-EvuiOS-Ts-Key", auth.key)
				}
				if auth.peer != "" {
					p.Out.Header.Set("X-EvuiOS-Ts-Peer", auth.peer)
				}
			}
		},
		Transport:     &http.Transport{DisableCompression: true, DisableKeepAlives: true, ResponseHeaderTimeout: 60 * time.Second},
		FlushInterval: -1,
		ErrorLog:      log.New(io.Discard, "", 0),
		ErrorHandler: func(w http.ResponseWriter, req *http.Request, err error) {
			http.Error(w, "EvuiOS 暂时没有运行，请稍后再试", 503)
		},
	}
}

func readTsnetKey() string {
	for _, p := range []string{at("tsnet.key"), filepath.Join(runRoot(), "tsnet.key")} {
		if b, err := os.ReadFile(p); err == nil {
			if k := strings.TrimSpace(string(b)); k != "" {
				return k
			}
		}
	}
	return ""
}

func (r *tailRun) web(ln net.Listener, secure bool) {
	proxy := tailProxy("127.0.0.1:" + strconv.Itoa(webPort))
	srv := &http.Server{
		ReadHeaderTimeout: 20 * time.Second,
		MaxHeaderBytes:    65536,
		IdleTimeout:       60 * time.Second,
		ErrorLog:          log.New(io.Discard, "", 0),
		Handler: http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
			owner, peerName, st := r.ownerPeer(req.RemoteAddr)
			if owner == "" || !tailHost(st, req.Host, secure) || req.Method == http.MethodConnect || req.URL.IsAbs() || !strings.HasPrefix(req.URL.Path, "/") {
				http.Error(w, "请使用车主自己的 Tailscale 账号和车上的地址", 403)
				return
			}
			if strings.HasSuffix(req.URL.Path, "/api/screen/live") {
				r.t.rememberViewer(peerName)
			}
			tsKey := readTsnetKey()
			hostIP := req.RemoteAddr
			if h, _, err := net.SplitHostPort(req.RemoteAddr); err == nil {
				hostIP = h
			}
			if ip, err := netip.ParseAddr(strings.Trim(hostIP, "[]")); err == nil {
				hostIP = ip.Unmap().String()
			}
			proxy.ServeHTTP(w, withTsProxyAuth(req, tsKey, hostIP))
		}),
	}
	if secure {
		ln = tls.NewListener(ln, &tls.Config{MinVersion: tls.VersionTLS12, GetCertificate: func(hello *tls.ClientHelloInfo) (*tls.Certificate, error) {
			name, st := r.owner(hello.Conn.RemoteAddr().String())
			if name == "" || !slices.Contains(st.CertDomains, hello.ServerName) {
				return nil, errors.New("invalid peer or name")
			}
			return r.lc.GetCertificate(hello)
		}})
	}
	defer srv.Close()
	_ = srv.Serve(ln)
}
