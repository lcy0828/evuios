package main

import (
	"context"
	"encoding/json"
	"net"
	"net/http"
	"net/netip"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"tailscale.com/client/local"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/net/netcheck"
	"tailscale.com/net/stun"
	"tailscale.com/tailcfg"
	"tailscale.com/types/logger"
)

type tailReport struct {
	mu      sync.Mutex
	running bool
	at      time.Time
	dm      *tailcfg.DERPMap
	full    *netcheck.Report
}

func (r *tailRun) check(ctx context.Context, lc *local.Client) error {
	r.report.mu.Lock()
	if r.report.running {
		r.report.mu.Unlock()
		return say("正在测速，请稍等")
	}
	r.report.running = true
	r.report.mu.Unlock()
	defer func() { r.report.mu.Lock(); r.report.running = false; r.report.mu.Unlock() }()
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	stop := context.AfterFunc(r.ctx, cancel)
	defer stop()
	dm, err := lc.CurrentDERPMap(ctx)
	if err != nil || dm == nil || len(dm.Regions) == 0 {
		return say("还没拿到中转列表")
	}
	// Only run a full report on request. Normal refreshes reuse tsnet's own
	// network observations without creating a second UDP mapping.
	c := netcheck.Client{NetMon: r.srv.Sys().NetMon.Get(), Logf: logger.Discard}
	if c.Standalone(ctx, ":0") != nil {
		return say("网络检查无法启动")
	}
	report, err := c.GetReport(ctx, dm, nil)
	if err != nil {
		return say("网络检查没完成，请稍后再试")
	}
	r.report.mu.Lock()
	r.report.dm, r.report.full, r.report.at = dm, report, time.Now()
	r.report.mu.Unlock()
	select {
	case r.wake <- struct{}{}:
	default:
	}
	return nil
}

func (r *tailRun) relayState(st *ipnstate.Status, v map[string]any) {
	sock := r.srv.Sys().MagicSock.Get()
	v["udp_port"] = sock.LocalPort()
	v["relay"] = st.Self.Relay
	report := sock.GetLastNetcheckReport(r.ctx)
	r.report.mu.Lock()
	dm, full, at := r.report.dm, r.report.full, r.report.at
	r.report.mu.Unlock()
	if dm == nil || time.Since(at) > 3*time.Minute {
		ctx, cancel := context.WithTimeout(r.ctx, time.Second)
		defer cancel()
		if latest, err := r.lc.CurrentDERPMap(ctx); err == nil {
			r.report.mu.Lock()
			dm = latest
			r.report.dm, r.report.at = dm, time.Now()
			r.report.mu.Unlock()
		}
	}
	if full != nil && time.Since(full.Now) < 3*time.Minute && (report == nil || full.Now.After(report.Now)) {
		report = full
	}
	if report == nil || dm == nil {
		return
	}
	v["net"] = map[string]any{"udp": report.UDP, "ipv6": report.IPv6, "hard_nat": report.MappingVariesByDestIP.EqualBool(true)}
	ids := dm.RegionIDs()
	slices.SortFunc(ids, report.RegionLatency.Compare)
	rows := make([]map[string]any, 0, len(ids))
	for _, id := range ids {
		region := dm.Regions[id]
		if !region.CanServeDERP() {
			continue
		}
		row := map[string]any{"code": region.RegionCode, "name": region.RegionName, "own": id >= 900 && id <= 999, "ms": nil}
		d := report.RegionLatency[id]
		if d == 0 && full != nil && time.Since(full.Now) < 3*time.Minute {
			d = full.RegionLatency[id]
		}
		if d > 0 {
			row["ms"] = max(1, d.Round(time.Millisecond).Milliseconds())
		}
		rows = append(rows, row)
	}
	v["relays"] = rows
}

// A user-supplied relay is never added to the tailnet automatically. The
// administrator merges this one region into the policy, so both ends see it.
type relayCandidate struct {
	Host string `json:"host"`
	Port int    `json:"port"`
	STUN int    `json:"stun_port"`
}

func (d relayCandidate) policy() string {
	node := map[string]any{"Name": "900a", "RegionID": 900, "HostName": d.Host, "DERPPort": d.Port, "STUNPort": d.STUN}
	region := map[string]any{"RegionID": 900, "RegionCode": "own", "RegionName": "我的中转", "Nodes": []any{node}}
	policy, _ := json.MarshalIndent(map[string]any{"derpMap": map[string]any{"Regions": map[string]any{"900": region}}}, "", "  ")
	return string(policy)
}

func publicRelay(ip netip.Addr) bool {
	ip = ip.Unmap()
	if !ip.IsGlobalUnicast() || ip.IsPrivate() || ip.Zone() != "" {
		return false
	}
	if ip.Is6() {
		return netip.MustParsePrefix("2000::/3").Contains(ip) && !netip.MustParsePrefix("2002::/16").Contains(ip)
	}
	for _, cidr := range []string{"0.0.0.0/8", "100.64.0.0/10", "169.254.0.0/16", "192.0.0.0/24", "198.18.0.0/15", "240.0.0.0/4"} {
		if netip.MustParsePrefix(cidr).Contains(ip) {
			return false
		}
	}
	return true
}

func tryRelay(ctx context.Context, req *http.Request) (any, error) {
	var d relayCandidate
	if json.NewDecoder(req.Body).Decode(&d) != nil || d.Port < 1 || d.Port > 65535 || d.STUN < 1 || d.STUN > 65535 || d.Host == "" || len(d.Host) > 253 || strings.ContainsAny(d.Host, "/\\@#[]%? \r\n\t") {
		return nil, say("请检查中转域名和两个端口")
	}
	if _, err := netip.ParseAddr(d.Host); err != nil && (!strings.Contains(d.Host, ".") || strings.Contains(d.Host, ":")) {
		return nil, say("请填写完整域名或公网地址")
	}
	ips, err := net.DefaultResolver.LookupNetIP(ctx, "ip", d.Host)
	if err != nil || len(ips) == 0 {
		return nil, say("找不到这个域名")
	}
	// Resolve once, pin the destination, disallow redirects and private networks.
	for _, ip := range ips {
		if !publicRelay(ip) {
			return nil, say("请用公网中转地址")
		}
	}
	ip := ips[0].Unmap()
	addr := netip.AddrPortFrom(ip, uint16(d.Port)).String()
	tr := &http.Transport{DisableKeepAlives: true, DialContext: func(ctx context.Context, network, _ string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, "tcp", addr)
	}}
	client := http.Client{Transport: tr, Timeout: 4 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	url := "https://" + net.JoinHostPort(d.Host, strconv.Itoa(d.Port)) + "/derp/probe"
	probe, err := http.NewRequestWithContext(ctx, http.MethodHead, url, nil)
	if err != nil {
		return nil, say("中转地址格式不对")
	}
	start := time.Now()
	res, err := client.Do(probe)
	if err != nil {
		return map[string]any{"ok": false, "why": "请检查 DERP 的 HTTPS 端口和证书"}, nil
	}
	res.Body.Close()
	if res.StatusCode != http.StatusOK || res.Header.Get("Access-Control-Allow-Origin") != "*" {
		return map[string]any{"ok": false, "why": "没有收到 DERP 的测速回应"}, nil
	}
	result := map[string]any{"ok": true, "ms": elapsedMS(start), "policy": d.policy(), "stun_ms": nil}
	conn, err := (&net.Dialer{}).DialContext(ctx, "udp", netip.AddrPortFrom(ip, uint16(d.STUN)).String())
	if err == nil {
		defer conn.Close()
		conn.SetDeadline(time.Now().Add(2 * time.Second))
		tx := stun.NewTxID()
		start = time.Now()
		if _, err = conn.Write(stun.Request(tx)); err == nil {
			var buf [1500]byte
			if n, err := conn.Read(buf[:]); err == nil {
				if got, _, err := stun.ParseResponse(buf[:n]); err == nil && got == tx {
					result["stun_ms"] = elapsedMS(start)
				}
			}
		}
	}
	return result, nil
}

func elapsedMS(start time.Time) int64 {
	return max(1, time.Since(start).Round(time.Millisecond).Milliseconds())
}
