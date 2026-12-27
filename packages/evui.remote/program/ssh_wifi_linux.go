package main

import (
	"context"
	"net"
	"syscall"

	"golang.org/x/sys/unix"
)

func listenSSHWifi(addr string) (net.Listener, error) {
	lc := net.ListenConfig{Control: func(_, _ string, raw syscall.RawConn) error {
		var bindErr error
		err := raw.Control(func(fd uintptr) { bindErr = unix.BindToDevice(int(fd), "wlan0") })
		if err != nil {
			return err
		}
		return bindErr
	}}
	return lc.Listen(context.Background(), "tcp4", addr)
}
