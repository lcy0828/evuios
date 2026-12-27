//go:build !linux

package main

import (
	"errors"
	"net"
)

func listenSSHWifi(string) (net.Listener, error) {
	return nil, errors.New("只在 Linux 车机上开放 Wi-Fi 连接")
}
