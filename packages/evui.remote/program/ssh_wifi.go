package main

import (
	"net"
	"net/netip"
)

// 只认车机加入 Wi-Fi 的接口。不用热点、LTE、以太网、Tailscale 或任意地址。
func sshWifiAddresses() map[netip.Addr]netip.Prefix {
	out := make(map[netip.Addr]netip.Prefix)
	i, err := net.InterfaceByName("wlan0")
	if err != nil || i.Flags&net.FlagUp == 0 {
		return out
	}
	addrs, err := i.Addrs()
	if err != nil {
		return out
	}
	for _, a := range addrs {
		p, err := netip.ParsePrefix(a.String())
		if err != nil || !p.Addr().Is4() || !p.Addr().IsPrivate() {
			continue
		}
		out[p.Addr()] = p
	}
	return out
}

func (sh *sshService) serveWifi(ln net.Listener) {
	defer func() {
		ln.Close()
		sh.mu.Lock()
		if addr := ln.Addr().String(); sh.listeners[addr] == ln {
			delete(sh.listeners, addr)
		}
		sh.mu.Unlock()
	}()
	for {
		conn, err := ln.Accept()
		if err != nil {
			return
		}
		// IP 改变后即使旧监听还没收走，也不允许从别的网段进来。
		src := conn.RemoteAddr().(*net.TCPAddr).AddrPort().Addr().Unmap()
		dst := conn.LocalAddr().(*net.TCPAddr).AddrPort().Addr().Unmap()
		if !src.IsPrivate() || !sshWifiAddresses()[dst].Contains(src) {
			conn.Close()
			continue
		}
		go sh.serve(conn, "", false, ln)
	}
}
