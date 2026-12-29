package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

// 一次只启动一个编码器。浏览器退出、切画质、收回许可时立即结束。
type screenService struct {
	mu      sync.Mutex
	store   *store
	journal *journal
	file    string
	active  *viewer
	panel   panelReader
	who     func(*http.Request) string
}

// CD_displayState 是中控界面的状态。面板通电、背光亮度和图像颜色都不能替代它。
// 只有打开远程页或播放视频期间才读取，多个窗口共用读数。
type panelReader struct {
	mu    sync.Mutex
	at    time.Time
	value string
	read  func() string
}

func (p *panelReader) current() string {
	p.mu.Lock()
	defer p.mu.Unlock()
	if time.Since(p.at) >= time.Second {
		p.value = p.read()
		p.at = time.Now()
	}
	return p.value
}

func readPanel() string {
	ctx, cancel := context.WithTimeout(context.Background(), 750*time.Millisecond)
	defer cancel()
	cmd := exec.CommandContext(ctx, "/usr/local/bin/get-local-dv", "VehicleService", "CD_displayState")
	cmd.WaitDelay = 100 * time.Millisecond
	out, err := cmd.Output()
	if err != nil {
		return "unknown"
	}
	return panelState(string(out))
}

func panelState(reply string) string {
	switch strings.TrimSpace(reply) {
	case "(true, '0')":
		return "off"
	case "(true, '3')":
		return "on"
	default:
		// 未适配的固件和模拟器仍然可以尝试播放。
		return "unknown"
	}
}

func (v *screenService) display() string {
	if !v.store.get().Screen.On {
		return "unknown"
	}
	return v.panel.current()
}

type viewer struct {
	Who     string `json:"who"`
	Quality string `json:"quality"`
	Since   int64  `json:"since"`
	cancel  context.CancelFunc
	frame   string // 来自网关的窗口标识，不下发、不记入日志
	done    chan struct{}
}

func newScreen(s *store, j *journal) *screenService {
	return &screenService{store: s, journal: j, file: filepath.Join(os.Getenv("EVUIOS_APP_DIR"), "native", "screen"), panel: panelReader{read: readPanel}}
}

func (v *screenService) state(display string) map[string]any {
	v.mu.Lock()
	defer v.mu.Unlock()
	watching := []*viewer{}
	if v.active != nil {
		watching = append(watching, v.active)
	}
	info, err := os.Stat(v.file)
	able := err == nil && info.Mode().IsRegular() && info.Mode()&0111 != 0
	state := map[string]any{"on": v.store.get().Screen.On, "display": display, "able": able, "watching": watching, "encoder": "software"}
	if !able {
		state["why"] = "车机缺少屏幕编码程序"
	}
	return state
}

func (v *screenService) stop() {
	v.mu.Lock()
	defer v.mu.Unlock()
	if v.active != nil {
		v.active.cancel()
	}
}

func (v *screenService) configure(w http.ResponseWriter, r *http.Request) {
	var opts struct {
		On *bool `json:"on"`
	}
	if json.NewDecoder(r.Body).Decode(&opts) != nil || opts.On == nil {
		refuse(w, 400, say("请选择打开或关闭"))
		return
	}
	if err := v.store.change(func(c *config) error { c.Screen.On = *opts.On; return nil }); err != nil {
		refuse(w, 500, err)
		return
	}
	if !*opts.On {
		v.stop()
		v.journal.add("已关闭远程查看车机屏幕")
	} else {
		v.journal.add("已允许远程查看车机屏幕")
	}
	answer(w, map[string]bool{"ok": true})
}

var qualities = map[string][]string{
	"save":   {"--size", "960x600", "--fps", "15", "--kbps", "700"},
	"smooth": {"--size", "1280x800", "--fps", "30", "--kbps", "2500"},
	"clear":  {"--size", "1920x1200", "--fps", "30", "--kbps", "5000"},
}

func (v *screenService) live(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query().Get("quality")
	if q == "" {
		q = "smooth"
	}
	args, valid := qualities[q]
	if !valid {
		refuse(w, 400, say("没有这种画质"))
		return
	}
	if v.display() == "off" {
		refuse(w, 409, say("中控已熄屏，亮屏后再看"))
		return
	}
	ctx, cancel := context.WithCancel(r.Context())
	defer cancel()
	frame := r.Header.Get("X-Forwarded-Prefix")
	v.mu.Lock()
	// 切画质时，上一条 HTTP 请求的断开可能比下一条的到达更晚。
	// 只允许同一个远程窗口接替自己，别的设备不能抢走画面。
	if old := v.active; old != nil && frame != "" && old.frame == frame {
		old.cancel()
		v.mu.Unlock()
		select {
		case <-old.done:
		case <-ctx.Done():
			return
		case <-time.After(time.Second):
		}
		v.mu.Lock()
	}
	if !v.store.get().Screen.On {
		v.mu.Unlock()
		refuse(w, 403, say("请先在车机的「远程」里允许看屏幕"))
		return
	}
	if v.active != nil {
		v.mu.Unlock()
		refuse(w, 409, say("已有设备在看，请稍后再试"))
		return
	}
	who := "远程设备"
	if v.who != nil {
		if name := strings.TrimSpace(v.who(r)); name != "" {
			who = name
		}
	}
	watching := &viewer{Who: who, Quality: q, Since: time.Now().UnixMilli(), cancel: cancel, frame: frame, done: make(chan struct{})}
	v.active = watching
	v.mu.Unlock()
	started := false
	defer func() {
		v.mu.Lock()
		v.active = nil
		close(watching.done)
		v.mu.Unlock()
		if started {
			v.journal.add(fmt.Sprintf("%s结束观看车机屏幕，共 %d 秒", watching.Who, (time.Now().UnixMilli()-watching.Since)/1000))
		}
	}()
	cmd := exec.CommandContext(ctx, v.file, args...)
	in, err := cmd.StdinPipe()
	if err != nil {
		refuse(w, 500, err)
		return
	}
	defer in.Close()
	out, err := cmd.StdoutPipe()
	if err != nil {
		refuse(w, 500, err)
		return
	}
	if err := cmd.Start(); err != nil {
		refuse(w, 503, say("无法启动屏幕编码程序"))
		return
	}
	defer func() { cancel(); _ = cmd.Wait() }()
	// 读取首帧前先确认抓屏成功，避免把错误消息交给解码器。
	var head [16]byte
	timer := time.AfterFunc(6*time.Second, cancel)
	_, err = io.ReadFull(out, head[:])
	timer.Stop()
	if err != nil || string(head[:4]) != "EVH2" {
		refuse(w, 503, say("读不到车机屏幕，请检查屏幕状态"))
		return
	}
	started = true
	v.journal.add(watching.Who + "开始观看车机屏幕")
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("X-EvuiOS-Viewing", "screen")
	ctl := http.NewResponseController(w)
	if _, err = w.Write(head[:]); err != nil {
		return
	}
	buf := make([]byte, 64*1024)
	check := time.NewTicker(2 * time.Second)
	defer check.Stop()
	for {
		n, err := out.Read(buf)
		select {
		case <-ctx.Done():
			return
		case <-check.C:
			if v.display() == "off" {
				return
			}
		default:
		}
		if n > 0 {
			_ = ctl.SetWriteDeadline(time.Now().Add(5 * time.Second))
			if _, e := w.Write(buf[:n]); e != nil || ctl.Flush() != nil {
				return
			}
		}
		if err != nil {
			return
		}
	}
}
