// “远程”的程序：Tailscale、SSH、把手机带到 EvuiOS、转发车机屏幕的画面。
//
// 同一个文件有两个角色。不带参数时是 page，由 EvuiOS 看护，只负责和页面说话；真正干活的是 channel，
// 由 EvuiOS 为内置应用单独管理，计划内更新可交接，正常停用时一起退出。
package main

import (
	"fmt"
	"os"
	"path/filepath"

	"tailscale.com/envknob"
)

// 编译时从清单里带进来。
var version = "0.0.0"

const (
	webPort   = 49601 // EvuiOS 的远程入口
	sshPort   = 49602 // 自己的 SSH，车主可以改
	peerPort  = 41642 // Tailscale 直连用的 UDP 端口，41641 被 PlaidBox 占着
	programs  = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
	usualBase = "/run/evuios-remote"
)

// 通道的文件夹。测试时换一个地方。
func base() string {
	if d := os.Getenv("EVUIOS_REMOTE_RUN"); d != "" {
		return d
	}
	return usualBase
}

func at(names ...string) string { return filepath.Join(append([]string{base()}, names...)...) }

func main() {
	// 不把任何日志传给 Tailscale。
	envknob.SetNoLogsNoSupport()
	os.Setenv("PATH", programs+":"+os.Getenv("PATH"))
	role := "page"
	if len(os.Args) > 1 {
		role = os.Args[1]
	}
	switch role {
	case "page":
		os.Exit(runPage())
	case "channel":
		os.Exit(runChannel())
	case "version", "--version":
		fmt.Println(version)
	default:
		fmt.Fprintln(os.Stderr, "用法：remote [page|channel|version]")
		os.Exit(64)
	}
}
