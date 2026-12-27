package main

import (
	"encoding/json"
	"errors"
	"io/fs"
	"log"
	"os"
	"path/filepath"
	"sync"
	"time"
)

// 车主定下来的东西，存在应用的数据文件夹里。
type config struct {
	Tailscale struct {
		On      bool   `json:"on"`
		Name    string `json:"name"`
		Control string `json:"control,omitempty"` // 自己的控制服务器，空的是官方
	} `json:"tailscale"`
	SSH struct {
		On       bool     `json:"on"`
		Port     int      `json:"port"`
		Wifi     bool     `json:"wifi"`
		Free     bool     `json:"free"`
		Password string   `json:"password,omitempty"` // 只有哈希
		Keys     []ownKey `json:"keys"`
	} `json:"ssh"`
	Screen struct {
		On bool `json:"on"`
	} `json:"screen"`
}

type ownKey struct {
	ID    string `json:"id"`
	Name  string `json:"name"`
	Kind  string `json:"kind"`
	Print string `json:"print"`
	Added int64  `json:"added"`
	Line  string `json:"line"`
}

func newConfig() config {
	var c config
	c.Tailscale.Name = "evuios"
	c.SSH.Port, c.SSH.Wifi, c.SSH.Free = sshPort, false, true
	return c
}

// 一次只有一个在改，改完先写到旁边再换上去，断电也不会只剩半个文件。
type store struct {
	dir string
	mu  sync.Mutex
	now config
}

func openStore(dir string) *store {
	s := &store{dir: dir, now: newConfig()}
	b, err := os.ReadFile(filepath.Join(dir, "remote.json"))
	switch {
	case errors.Is(err, fs.ErrNotExist):
	case err != nil:
		log.Printf("读不到设置：%v", err)
	default:
		if err := json.Unmarshal(b, &s.now); err != nil {
			// 留着给人看，不要一声不响地覆盖。
			log.Printf("设置文件坏了，先用最初的：%v", err)
			_ = os.Rename(filepath.Join(dir, "remote.json"), filepath.Join(dir, "remote.json.bad"))
			s.now = newConfig()
		}
	}
	return s
}

func (s *store) get() config {
	s.mu.Lock()
	defer s.mu.Unlock()
	c := s.now
	c.SSH.Keys = append([]ownKey(nil), c.SSH.Keys...)
	return c
}

func (s *store) change(f func(*config) error) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	next := s.now
	next.SSH.Keys = append([]ownKey(nil), next.SSH.Keys...)
	if err := f(&next); err != nil {
		return err
	}
	b, _ := json.MarshalIndent(next, "", " ")
	if err := writeFile(filepath.Join(s.dir, "remote.json"), b, 0o600); err != nil {
		return say("存不下设置，空间可能满了")
	}
	s.now = next
	return nil
}

func writeFile(path string, b []byte, mode os.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return err
	}
	f, err := os.CreateTemp(filepath.Dir(path), ".new-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	_, err = f.Write(b)
	if e := f.Chmod(mode); err == nil {
		err = e
	}
	if e := f.Sync(); err == nil {
		err = e
	}
	if e := f.Close(); err == nil {
		err = e
	}
	if err != nil {
		return err
	}
	return os.Rename(f.Name(), path)
}

// ---------------------------------------------------------------- 使用记录

type entry struct {
	At   int64  `json:"at"`
	Text string `json:"text"`
}

const mostEntries = 100

// 谁在什么时候连上来、看了什么、改了什么。新的在前。
type journal struct {
	path  string
	mu    sync.Mutex
	all   []entry
	later *time.Timer
	told  func()
}

func openJournal(dir string, told func()) *journal {
	j := &journal{path: filepath.Join(dir, "log.json"), told: told}
	if b, err := os.ReadFile(j.path); err == nil {
		_ = json.Unmarshal(b, &j.all)
	}
	return j
}

func (j *journal) add(text string) {
	log.Print(text)
	j.mu.Lock()
	j.all = append([]entry{{At: time.Now().UnixMilli(), Text: text}}, j.all...)
	if len(j.all) > mostEntries {
		j.all = j.all[:mostEntries]
	}
	if j.later == nil {
		j.later = time.AfterFunc(2*time.Second, j.save)
	}
	j.mu.Unlock()
	j.told()
}

func (j *journal) save() {
	j.mu.Lock()
	b, _ := json.Marshal(j.all)
	j.later = nil
	j.mu.Unlock()
	if err := writeFile(j.path, b, 0o600); err != nil {
		log.Printf("存不下使用记录：%v", err)
	}
}

func (j *journal) view() []entry {
	j.mu.Lock()
	defer j.mu.Unlock()
	return append([]entry{}, j.all...)
}
