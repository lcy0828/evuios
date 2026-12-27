package main

import (
	"context"
	"crypto/subtle"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
)

func serveLocal(ctx context.Context, l net.Listener, h http.Handler) error {
	srv := http.Server{Handler: h, ReadHeaderTimeout: 5 * time.Second, IdleTimeout: 30 * time.Second, MaxHeaderBytes: 32 << 10}
	done := make(chan struct{})
	defer close(done)
	go func() {
		select {
		case <-ctx.Done():
			_ = srv.Close()
		case <-done:
		}
	}()
	err := srv.Serve(l)
	if errors.Is(err, http.ErrServerClosed) {
		return nil
	}
	return err
}

func pageHandler(key string, next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if key == "" || subtle.ConstantTimeCompare([]byte(r.Header.Get("X-EvuiOS-Key")), []byte(key)) != 1 || !strings.HasPrefix(r.URL.Path, "/api/") {
			refuse(w, 403, say("请从 EvuiOS 打开"))
			return
		}
		r.Header.Del("X-EvuiOS-Key")
		next.ServeHTTP(w, r)
	})
}

// 只有签名的内置版才由系统另起通道。开发版只跑当前进程。
func runPage() int {
	key := os.Getenv("EVUIOS_PAGE_KEY")
	port, err := strconv.Atoi(os.Getenv("PORT"))
	if key == "" || err != nil || port < 1024 || port > 65535 {
		log.Print("请由 EvuiOS 启动")
		return 1
	}
	l, err := net.Listen("tcp4", fmt.Sprintf("127.0.0.1:%d", port))
	if err != nil {
		log.Print(err)
		return 1
	}
	defer l.Close()
	ctx, cancel := signal.NotifyContext(context.Background(), syscall.SIGTERM, os.Interrupt)
	defer cancel()
	var handler http.Handler
	if os.Getenv("EVUIOS_REMOTE_RUN") == "" {
		a, err := startRemote(os.Getenv("EVUIOS_DATA_DIR"))
		if err != nil {
			log.Print(err)
			return 1
		}
		defer a.close()
		handler = a
	} else {
		tr := &http.Transport{DisableCompression: true, DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			return (&net.Dialer{Timeout: time.Second}).DialContext(ctx, "unix", at("door.sock"))
		}}
		defer tr.CloseIdleConnections()
		client := &http.Client{Transport: tr, Timeout: 2 * time.Second}
		tell := func(path string) bool {
			resp, e := client.Post("http://channel/"+path+"?version="+version, "text/plain", nil)
			if e != nil {
				return false
			}
			defer resp.Body.Close()
			_, _ = io.Copy(io.Discard, resp.Body)
			return resp.StatusCode == 200
		}
		// 退出时只有计划内的整机软件更新可要求交接。普通停用直接停止。
		ok := false
		for i := 0; i < 50 && ctx.Err() == nil; i++ {
			if tell("lease") {
				ok = true
				break
			}
			time.Sleep(100 * time.Millisecond)
		}
		if !ok {
			log.Print("远程后台没有启动")
			return 1
		}
		heartbeat := make(chan bool, 1)
		go func() {
			for {
				select {
				case <-ctx.Done():
					heartbeat <- true
					return
				case <-time.After(3 * time.Second):
					if !tell("lease") {
						heartbeat <- false
						cancel()
						return
					}
				}
			}
		}()
		handler = &httputil.ReverseProxy{Transport: tr, FlushInterval: -1, Rewrite: func(p *httputil.ProxyRequest) {
			p.Out.URL.Scheme = "http"
			p.Out.URL.Host = "channel"
			p.Out.Host = "channel"
		}}
		err = serveLocal(ctx, l, pageHandler(key, handler))
		cancel()
		if !<-heartbeat {
			return 1
		}
		tell("release")
		if err != nil {
			log.Print(err)
			return 1
		}
		return 0
	}
	if err := serveLocal(ctx, l, pageHandler(key, handler)); err != nil {
		log.Print(err)
		return 1
	}
	return 0
}

// 内置应用独有的本地通道，有短期租约。正常关闭立即停，升级期间最多等两分钟。
// 新版本接管后等已有 SSH 会话结束再换程序，不写自启动项。
func runChannel() int {
	if os.Getenv("EVUIOS_REMOTE_RUN") == "" {
		return 1
	}
	lock, err := os.OpenFile(at("lock"), os.O_CREATE|os.O_RDWR, 0600)
	if err != nil {
		return 1
	}
	defer lock.Close()
	if syscall.Flock(int(lock.Fd()), syscall.LOCK_EX|syscall.LOCK_NB) != nil {
		return 0
	}
	_ = os.Remove(at("door.sock"))
	l, err := net.Listen("unix", at("door.sock"))
	if err != nil {
		log.Print(err)
		return 1
	}
	defer l.Close()
	ctx, cancel := signal.NotifyContext(context.Background(), syscall.SIGTERM, os.Interrupt)
	defer cancel()
	var mu sync.Mutex
	var app *remoteService
	until := time.Now().Add(15 * time.Second)
	mux := http.NewServeMux()
	mux.HandleFunc("POST /lease", func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		if app == nil {
			a, e := startRemote(os.Getenv("EVUIOS_DATA_DIR"))
			if e != nil {
				refuse(w, 500, e)
				return
			}
			app = a
		}
		if r.URL.Query().Get("version") != version && !app.ssh.hasSessions() {
			w.WriteHeader(409)
			cancel()
			return
		}
		until = time.Now().Add(15 * time.Second)
	})
	mux.HandleFunc("POST /release", func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		if _, e := os.Stat(filepath.Join(base(), "..", "again")); e == nil {
			until = time.Now().Add(2 * time.Minute)
			if app != nil {
				app.screen.stop()
			}
		} else {
			cancel()
		}
	})
	mux.HandleFunc("POST /enroll", func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		a := app
		mu.Unlock()
		if a == nil {
			http.NotFound(w, r)
			return
		}
		a.enroll(w, r)
	})
	mux.HandleFunc("/api/", func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		a := app
		mu.Unlock()
		if a == nil {
			http.NotFound(w, r)
			return
		}
		a.ServeHTTP(w, r)
	})
	go func() {
		for {
			select {
			case <-ctx.Done():
				return
			case <-time.After(time.Second):
				mu.Lock()
				expired := time.Now().After(until)
				mu.Unlock()
				if expired {
					cancel()
					return
				}
			}
		}
	}()
	err = serveLocal(ctx, l, mux)
	mu.Lock()
	a := app
	mu.Unlock()
	if a != nil {
		a.close()
	}
	if err != nil {
		log.Print(err)
		return 1
	}
	return 0
}
