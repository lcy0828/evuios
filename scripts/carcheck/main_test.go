package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
)

func TestEveryLibraryAndFirmwareMustMatch(t *testing.T) {
	cars := []profile{{Firmware: []string{"test"}, GUI: "gui", Framework: "framework", Qt: "qt"}}
	if !match(cars, "test", "gui", "framework", "qt") {
		t.Fatal("known profile not recognised")
	}
	for _, v := range [][4]string{{"unknown", "gui", "framework", "qt"}, {"test", "x", "framework", "qt"}, {"test", "gui", "", "qt"}, {"test", "gui", "framework", "x"}} {
		if match(cars, v[0], v[1], v[2], v[3]) {
			t.Fatal("accepted partial profile")
		}
	}
}

func TestUnrecognisedFirmwareKeepsThePlatform(t *testing.T) {
	root := t.TempDir()
	for _, dir := range []string{"proc", "etc", "usr/tesla/UI/assets/web-apps"} {
		if err := os.MkdirAll(filepath.Join(root, dir), 0755); err != nil {
			t.Fatal(err)
		}
	}
	cpu := filepath.Join(root, "proc/cpuinfo")
	if err := os.WriteFile(cpu, []byte("vendor_id : AuthenticAMD"), 0600); err != nil {
		t.Fatal(err)
	}
	if mode, err := compatible(&index{}, root); err != nil || mode != "basic" {
		t.Fatalf("mode %q %v", mode, err)
	}
	if err := os.WriteFile(cpu, []byte("GenuineIntel"), 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := compatible(&index{}, root); err == nil {
		t.Fatal("unexpected support for another platform")
	}
}

func TestOfficialManifest(t *testing.T) {
	pub, secret, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	prev := publisher
	defer func() { publisher = prev }()
	publisher = hex.EncodeToString(pub)
	data := []byte(`{"schema":"evuios-repo/v2","repo_id":"evui.online","platform":{"version":"1.2.3","download_url":"https://dl.evui.cn/system/releases/v1.2.3/evuios-linux-amd64.tar.gz","size_bytes":47,"sha256_hex":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}}`)
	sum := sha256.Sum256(data)
	sig, err := json.Marshal(envelope{publisher, hex.EncodeToString(sum[:]), hex.EncodeToString(ed25519.Sign(secret, sum[:]))})
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	write := func(name string, b []byte) {
		if err := os.WriteFile(filepath.Join(dir, name), b, 0600); err != nil {
			t.Fatal(err)
		}
	}
	write("repo.json", data)
	write("repo.json.sig.json", sig)
	if _, err := verify(dir); err != nil {
		t.Fatal(err)
	}
	write("repo.json", append(data, ' '))
	if _, err := verify(dir); err == nil {
		t.Fatal("accepted changed bytes")
	}
	write("repo.json", data)
	publisher = string(make([]byte, 64))
	if _, err := verify(dir); err == nil {
		t.Fatal("accepted untrusted publisher")
	}
}
