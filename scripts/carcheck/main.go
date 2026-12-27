// The installation shell only needs a local, static ELF reader and a verifier
// for the same official manifest that EvuiOS trusts for OTA. No network or writes.
package main

import (
	"bytes"
	"crypto/ed25519"
	"crypto/sha256"
	"debug/elf"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"syscall"
)

var builtin string
var publisher string // injected from official/publisher.pub at release time

type envelope struct {
	Publisher string `json:"publisher_pubkey_hex"`
	Hash      string `json:"sha256_hex"`
	Signature string `json:"signature_hex"`
}
type profile struct {
	Firmware           []string
	GUI, Framework, Qt string
}
type index struct {
	Schema   string
	ID       string `json:"repo_id"`
	Platform struct {
		Version string
		Size    int64  `json:"size_bytes"`
		URL     string `json:"download_url"`
		Hash    string `json:"sha256_hex"`
	}
	Table struct{ Cars []profile } `json:"car_table"`
}

func read(path string, limit int64) ([]byte, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	b, err := io.ReadAll(io.LimitReader(f, limit+1))
	if int64(len(b)) > limit {
		return nil, errors.New("文件过大")
	}
	return b, err
}

func verify(dir string) (*index, error) {
	b, err := read(filepath.Join(dir, "repo.json"), 4<<20)
	if err != nil {
		return nil, err
	}
	s, err := read(filepath.Join(dir, "repo.json.sig.json"), 65536)
	if err != nil {
		return nil, err
	}
	var e envelope
	key, err := hex.DecodeString(publisher)
	if err != nil || len(key) != ed25519.PublicKeySize || json.Unmarshal(s, &e) != nil || e.Publisher != publisher {
		return nil, errors.New("系统索引发布者不符")
	}
	sum := sha256.Sum256(b)
	sig, err := hex.DecodeString(e.Signature)
	if err != nil || e.Hash != hex.EncodeToString(sum[:]) || !ed25519.Verify(key, sum[:], sig) {
		return nil, errors.New("系统索引验签失败，请重新下载")
	}
	var r index
	if json.Unmarshal(b, &r) != nil || r.Schema != "evuios-repo/v2" || r.ID != "evui.online" {
		return nil, errors.New("不是 EvuiOS 官方系统索引")
	}
	p := r.Platform
	if !regexp.MustCompile(`^[0-9]+\.[0-9]+\.[0-9]+$`).MatchString(p.Version) ||
		!regexp.MustCompile(`^[0-9a-f]{64}$`).MatchString(p.Hash) ||
		p.Size <= 0 || p.Size > 512<<20 ||
		p.URL != "https://dl.evui.cn/system/releases/v"+p.Version+"/evuios-linux-amd64.tar.gz" {
		return nil, errors.New("无效的系统版本、校验值、文件大小或下载地址")
	}
	return &r, nil
}

// Read the GNU ELF build ID from disk. Never load a library or touch a running UI.
func buildID(name string) string {
	f, err := elf.Open(name)
	if err != nil {
		return ""
	}
	defer f.Close()
	if f.Machine != elf.EM_X86_64 || f.Class != elf.ELFCLASS64 || f.Type != elf.ET_DYN {
		return ""
	}
	for _, ph := range f.Progs {
		if ph.Type != elf.PT_NOTE || ph.Filesz > 1<<20 {
			continue
		}
		b, err := io.ReadAll(io.LimitReader(ph.Open(), int64(ph.Filesz)))
		if err != nil {
			continue
		}
		for len(b) >= 12 {
			n, d, t := int(f.ByteOrder.Uint32(b)), int(f.ByteOrder.Uint32(b[4:])), f.ByteOrder.Uint32(b[8:])
			end := 12 + ((n + 3) &^ 3) + ((d + 3) &^ 3)
			if end > len(b) {
				break
			}
			if t == 3 && n == 4 && d == 20 && bytes.Equal(b[12:16], []byte("GNU\x00")) {
				return hex.EncodeToString(b[16:36])
			}
			b = b[end:]
		}
	}
	return ""
}

func library(dir, soname string) string {
	// Prefer the system SONAME symlink. Ambiguous versions fail closed.
	path := filepath.Join(dir, soname)
	if _, err := os.Stat(path); err == nil {
		return buildID(path)
	}
	matches, _ := filepath.Glob(path + ".*")
	var id string
	for _, file := range matches {
		next := buildID(file)
		if next == "" || (id != "" && next != id) {
			return ""
		}
		id = next
	}
	return id
}

// Only the daemon's root-owned, non-writable table of host library IDs is
// eligible for an offline recheck. The plugin also checks its live host at load.
func updatedProfiles(path string) []profile {
	f, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil
	}
	defer f.Close()
	st, err := f.Stat()
	if err != nil || !st.Mode().IsRegular() || st.Size() > 4<<20 || st.Mode().Perm()&022 != 0 || st.Sys().(*syscall.Stat_t).Uid != 0 {
		return nil
	}
	b, err := io.ReadAll(io.LimitReader(f, 4<<20))
	if err != nil || !bytes.HasPrefix(b, []byte("evuios-car-table 1 ")) {
		return nil
	}
	var ps []profile
	for _, line := range strings.Split(string(b), "\n") {
		fields := strings.Fields(line)
		if len(fields) == 9 && fields[0] == "car" {
			ps = append(ps, profile{GUI: fields[1], Framework: fields[2], Qt: fields[3]})
		} else if len(fields) > 1 && fields[0] == "firmware" && len(ps) > 0 {
			ps[len(ps)-1].Firmware = append(ps[len(ps)-1].Firmware, fields[1:]...)
		}
	}
	return ps
}

func match(cars []profile, version, gui, framework, qt string) bool {
	if gui == "" || framework == "" || qt == "" || version == "" {
		return false
	}
	for _, p := range cars {
		if p.GUI == gui && p.Framework == framework && p.Qt == qt {
			for _, v := range p.Firmware {
				if v == version {
					return true
				}
			}
		}
	}
	return false
}

func compatible(r *index, root string) (string, error) {
	fw, _ := read(filepath.Join(root, "etc/customer-version"), 256)
	version := strings.TrimSpace(string(fw))
	fmt.Fprintf(os.Stderr, "车机固件 %q\n", version)
	cpu, _ := read(filepath.Join(root, "proc/cpuinfo"), 2<<20)
	if !bytes.Contains(cpu, []byte("AuthenticAMD")) {
		return "", errors.New("仅支持 AMD 车机，未识别到 AMD 处理器")
	}
	ui := filepath.Join(root, "usr/tesla/UI")
	if st, err := os.Stat(filepath.Join(ui, "assets/web-apps")); err != nil || !st.IsDir() {
		return "", errors.New("没有找到 Tesla 车机应用目录")
	}
	gui := library(filepath.Join(ui, "lib"), "libQtCarGUI.so.1")
	framework := library(filepath.Join(ui, "lib"), "libQtCarUIFramework.so.1")
	qt := library(filepath.Join(root, "usr/lib"), "libQtCore.so.4")
	for _, part := range [][2]string{{"QtCarGUI", gui}, {"QtCarUIFramework", framework}, {"QtCore", qt}} {
		id := part[1]
		if id == "" {
			id = "无法读取"
		}
		fmt.Fprintf(os.Stderr, "  %s  %s\n", part[0], id)
	}
	for _, dev := range [][2]string{{"投屏图形设备", "dev/dri/renderD128"}, {"热点无线网卡", "sys/class/net/wlan0"}} {
		state := "已检测到"
		if _, err := os.Stat(filepath.Join(root, dev[1])); err != nil {
			state = "未检测到"
		}
		fmt.Fprintf(os.Stderr, "  %s  %s\n", dev[0], state)
	}
	if match(r.Table.Cars, version, gui, framework, qt) {
		fmt.Fprintln(os.Stderr, "原生库匹配，插件加载时还会再次核对。")
		return "native", nil
	}
	fmt.Fprintln(os.Stderr, "基础模式：车机固件或原生库未匹配，停用原生插件，车辆总线只读。")
	return "basic", nil
}

func main() {
	if len(os.Args) != 2 {
		os.Exit(2)
	}
	boot := os.Args[1] == "--boot"
	r := new(index)
	var err error
	if boot {
		var raw []byte
		raw, err = base64.StdEncoding.DecodeString(builtin)
		if err == nil {
			err = json.Unmarshal(raw, &r.Table)
		}
		r.Table.Cars = append(r.Table.Cars, updatedProfiles("/opt/games/usr/evuios/car-table")...)
	} else {
		r, err = verify(os.Args[1])
	}
	var mode string
	if err == nil {
		mode, err = compatible(r, "/")
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "检查失败：", err)
		os.Exit(1)
	}
	if boot {
		fmt.Println(mode)
		return
	}
	fmt.Println(r.Platform.Version, r.Platform.Size, r.Platform.Hash, mode)
}
