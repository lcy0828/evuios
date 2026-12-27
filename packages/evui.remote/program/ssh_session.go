package main

import (
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"regexp"
	"time"

	"github.com/creack/pty"
	"github.com/pkg/sftp"
	glider "github.com/tailscale/gliderssh"
)

func sshHome() string {
	if info, err := os.Stat("/root"); err == nil && info.IsDir() {
		return "/root"
	}
	return "/"
}

func sshSFTP(s glider.Session) {
	srv, err := sftp.NewServer(s, sftp.WithServerWorkingDirectory(sshHome()))
	if err == nil {
		defer srv.Close()
		err = srv.Serve()
	}
	if err != nil && !errors.Is(err, io.EOF) {
		s.Exit(1)
	}
}

var sshTerm = regexp.MustCompile(`^[a-zA-Z0-9._+-]{1,64}$`)

func sshShell(s glider.Session) {
	if err := runSSHShell(s); err != nil {
		var e *exec.ExitError
		if errors.As(err, &e) && e.ExitCode() >= 0 {
			s.Exit(e.ExitCode())
			return
		}
		fmt.Fprintln(s.Stderr(), "无法启动命令，或会话已结束。")
		s.Exit(1)
	}
}

func runSSHShell(s glider.Session) error {
	shell := "/bin/bash"
	if _, err := os.Stat(shell); err != nil {
		shell = "/bin/sh"
	}
	cmd := exec.CommandContext(s.Context(), shell)
	if raw := s.RawCommand(); raw != "" {
		cmd.Args = append(cmd.Args, "-c", raw)
	}
	cmd.Dir = sshHome()
	// 不将服务的密钥、认证头或客户端任意指定的环境传入终端。
	cmd.Env = []string{"PATH=" + programs, "HOME=" + cmd.Dir, "SHELL=" + shell, "USER=root", "LOGNAME=root", "LANG=C.UTF-8"}
	if d := os.Getenv("DISPLAY"); d != "" {
		cmd.Env = append(cmd.Env, "DISPLAY="+d)
	}
	cmd.WaitDelay = 2 * time.Second
	req, changes, interactive := s.Pty()
	if !interactive {
		cmd.Stdout = s
		cmd.Stderr = s.Stderr()
		// 单独复制输入，避免无输入的短命令一直等待客户关闭标准输入。
		in, err := cmd.StdinPipe()
		if err != nil {
			return err
		}
		if err = cmd.Start(); err != nil {
			in.Close()
			return err
		}
		go func() { defer in.Close(); io.Copy(in, s) }()
		return cmd.Wait()
	}

	term := req.Term
	if !sshTerm.MatchString(term) {
		term = "xterm"
	}
	cmd.Env = append(cmd.Env, "TERM="+term)
	s.DisablePTYEmulation()
	size := func(w glider.Window) *pty.Winsize {
		if w.Height <= 0 || w.Width <= 0 {
			return nil
		}
		return &pty.Winsize{Rows: uint16(min(65535, w.Height)), Cols: uint16(min(65535, w.Width))}
	}
	tty, err := pty.StartWithSize(cmd, size(req.Window))
	if err != nil {
		return err
	}
	defer tty.Close()
	go func() {
		for w := range changes {
			if ws := size(w); ws != nil {
				pty.Setsize(tty, ws)
			}
		}
	}()
	go func() { io.Copy(tty, s) }()
	done := make(chan struct{})
	go func() { defer close(done); io.Copy(s, tty) }()
	err = cmd.Wait()
	// 让末尾输出先到客户端。后台子进程可能仍占着终端，不能无限等待。
	select {
	case <-done:
	case <-s.Context().Done():
	case <-time.After(2 * time.Second):
	}
	return err
}
