package server

import (
	"archive/tar"
	"archive/zip"
	"bytes"
	"compress/gzip"
	"encoding/json"
	"io"
	"net"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func fakeFile(magicAt int, magic string) []byte {
	b := make([]byte, 2<<20)
	copy(b[magicAt:], magic)
	return b
}

// TestRescueKit: the build kit carries this server's address and
// fingerprint; its Linux wrapper (with a stand-in for build.sh) packs a
// result that the upload accepts and publishes.
func TestRescueKit(t *testing.T) {
	s := testServer(t)
	admin := &user{Name: "admin", Role: "admin"}
	app := t.TempDir()
	old := appDir
	appDir = func() string { return app }
	defer func() { appDir = old }()
	write := func(p string, b []byte) {
		os.MkdirAll(filepath.Dir(p), 0o755)
		if err := os.WriteFile(p, b, 0o644); err != nil {
			t.Fatal(err)
		}
	}
	write(filepath.Join(app, "rescue", "winpe", "build.ps1"), []byte("param()\r\n"))
	write(filepath.Join(app, "rescue", "winpe", "winpe.jpg"), []byte("jpg"))
	// stand-in for debootstrap & co.: writes results in the expected format
	write(filepath.Join(app, "rescue", "linux", "build.sh"), []byte(`#!/bin/bash
set -e
while [ $# -gt 0 ]; do case "$1" in --out) OUT="$2"; shift 2;; --server) echo "server=$2" > "$TMPDIR/args"; shift 2;; *) shift;; esac; done
mkdir -p "$OUT"
head -c 2097152 /dev/zero > "$OUT/linux-vmlinuz"; printf 'HdrS' | dd of="$OUT/linux-vmlinuz" bs=1 seek=514 conv=notrunc 2>/dev/null
{ printf '\x28\xb5\x2f\xfd'; head -c 2097152 /dev/zero; } > "$OUT/linux-initrd.img"
`))
	for _, p := range []string{"windows-amd64", "linux-amd64"} {
		write(s.path("agents", p, "VERSION"), []byte("0.9.9\n"))
	}
	write(s.path("agents", "windows-amd64", "bastion-agent.exe"), []byte("MZ"))
	write(s.path("agents", "linux-amd64", "bastion-agent"), []byte("ELF"))

	get := func(kind string) []byte {
		rec := httptest.NewRecorder()
		req := httptest.NewRequest("GET", "/api/rescue/kit/"+kind, nil)
		req.SetPathValue("kind", kind)
		s.handleRescueKit(rec, req, admin)
		if rec.Code != 200 {
			t.Fatalf("Build-Paket %s: %d %s", kind, rec.Code, rec.Body)
		}
		return rec.Body.Bytes()
	}
	upload := func(b []byte) (int, string) {
		rec := httptest.NewRecorder()
		s.handleRescueUpload(rec, httptest.NewRequest("POST", "/api/rescue/upload", bytes.NewReader(b)), admin)
		return rec.Code, rec.Body.String()
	}

	// WinPE kit: ZIP with wrapper, scripts and agent
	kit := get("winpe")
	zr, err := zip.NewReader(bytes.NewReader(kit), int64(len(kit)))
	if err != nil {
		t.Fatal(err)
	}
	names := map[string]string{}
	for _, f := range zr.File {
		rc, _ := f.Open()
		b, _ := io.ReadAll(rc)
		rc.Close()
		names[strings.TrimPrefix(f.Name, "bastion-rescue-kit-winpe/")] = string(b)
	}
	for _, n := range []string{"LIESMICH.txt", "bauen.cmd", "bauen.ps1", "build.ps1", "winpe.jpg", "bastion-agent.exe", "treiber/"} {
		if _, ok := names[n]; !ok {
			t.Errorf("Build-Paket WinPE ohne %s", n)
		}
	}
	if ps := names["bauen.ps1"]; !strings.Contains(ps, "'"+s.fp+"'") || !strings.Contains(ps, "'"+s.PublicURL()+"'") || !strings.Contains(ps, "'0.9.9'") {
		t.Errorf("bauen.ps1 ohne Server-Daten:\n%s", ps)
	}

	// WinPE upload as the wrapper packs it
	zipOf := func(files map[string][]byte) []byte {
		var b bytes.Buffer
		zw := zip.NewWriter(&b)
		for n, d := range files {
			w, _ := zw.Create(n)
			w.Write(d)
		}
		zw.Close()
		return b.Bytes()
	}
	manifest := func(kind, fp string) []byte {
		b, _ := json.Marshal(rescueManifestT{Kind: kind, Server: s.PublicURL(), Fingerprint: fp, Agent: "0.9.9", Built: "2026-12-17T10:00:00Z"})
		return b
	}
	wim, iso := fakeFile(0, "MSWIM\x00\x00\x00"), fakeFile(0x8001, "CD001")
	for name, c := range map[string]struct {
		files map[string][]byte
		want  string
	}{
		"ohne Manifest":   {map[string][]byte{"winpe.wim": wim, "bastion-rescue-winpe.iso": iso}, "fehlt"},
		"anderer Server":  {map[string][]byte{rescueManifest: manifest("winpe", "abcd"), "winpe.wim": wim, "bastion-rescue-winpe.iso": iso}, "anderen Bastion-Server"},
		"ISO fehlt":       {map[string][]byte{rescueManifest: manifest("winpe", s.fp), "winpe.wim": wim}, "bastion-rescue-winpe.iso fehlt"},
		"falsches Format": {map[string][]byte{rescueManifest: manifest("winpe", s.fp), "winpe.wim": iso, "bastion-rescue-winpe.iso": iso}, "Format"},
		"kein Archiv":     {nil, "ZIP- oder tar.gz"},
	} {
		body := []byte("hallo welt")
		if c.files != nil {
			body = zipOf(c.files)
		}
		if code, msg := upload(body); code != 400 || !strings.Contains(msg, c.want) {
			t.Errorf("%s: %d %s", name, code, msg)
		}
	}
	if _, err := os.Stat(s.path("rescue", "winpe.wim")); err == nil {
		t.Fatal("abgelehnter Upload wurde trotzdem bereitgestellt")
	}
	if code, msg := upload(zipOf(map[string][]byte{"ergebnis/" + rescueManifest: manifest("winpe", strings.ToUpper(s.fp)),
		"ergebnis/winpe.wim": wim, "ergebnis/bastion-rescue-winpe.iso": iso, "ergebnis/anderes.txt": []byte("x")})); code != 200 {
		t.Fatalf("WinPE-Upload: %d %s", code, msg)
	}
	if b, _ := os.ReadFile(s.path("rescue", "winpe.wim")); !bytes.Equal(b, wim) {
		t.Error("winpe.wim nicht bereitgestellt")
	}
	if _, err := os.Stat(s.path("rescue", "anderes.txt")); err == nil {
		t.Error("fremde Datei bereitgestellt")
	}
	var built map[string]any
	json.Unmarshal([]byte(s.setting("rescue_built", "")), &built)
	if built["source"] != "upload" || built["agent"] != "0.9.9" {
		t.Errorf("rescue_built: %v", built)
	}

	// Linux kit: tar.gz; its wrapper runs, packs and the upload takes it
	kit = get("linux")
	if runtime.GOOS == "windows" {
		return
	}
	if _, err := exec.LookPath("bash"); err != nil {
		t.Skip("bash fehlt")
	}
	dir := t.TempDir()
	gz, err := gzip.NewReader(bytes.NewReader(kit))
	if err != nil {
		t.Fatal(err)
	}
	tr := tar.NewReader(gz)
	for {
		h, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			t.Fatal(err)
		}
		p := filepath.Join(dir, h.Name)
		if h.Typeflag == tar.TypeDir {
			os.MkdirAll(p, 0o755)
			continue
		}
		b, _ := io.ReadAll(tr)
		os.WriteFile(p, b, os.FileMode(h.Mode))
	}
	kitDir := filepath.Join(dir, "bastion-rescue-kit-linux")
	cmd := exec.Command("bash", filepath.Join(kitDir, "bauen.sh"))
	cmd.Env = append(os.Environ(), "TMPDIR="+dir)
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("bauen.sh: %v\n%s", err, out)
	}
	if args, _ := os.ReadFile(filepath.Join(dir, "args")); !strings.Contains(string(args), s.PublicURL()) {
		t.Errorf("build.sh ohne Server-Adresse: %q", args)
	}
	res, err := os.ReadFile(filepath.Join(kitDir, "bastion-rescue-linux-upload.tar.gz"))
	if err != nil {
		t.Fatal(err)
	}
	write(s.path("rescue", "bastion-rescue-linux.iso"), iso) // old state
	if code, msg := upload(res); code != 200 || !strings.Contains(msg, "bastion-rescue-linux.iso entfernt") {
		t.Fatalf("Linux-Upload: %d %s", code, msg)
	}
	for _, n := range []string{"linux-vmlinuz", "linux-initrd.img"} {
		if fi, err := os.Stat(s.path("rescue", n)); err != nil || fi.Size() < 1<<20 {
			t.Errorf("%s nicht bereitgestellt", n)
		}
	}
	if s.setting("rescue_linux_built", "") == "" {
		t.Error("rescue_linux_built fehlt")
	}
}

// TestRescueUploadThroughHandler: the upload passes the size limit for
// JSON requests, but only with an admin login.
func TestRescueUploadThroughHandler(t *testing.T) {
	s := testServer(t)
	body := strings.Repeat("x", 6<<20)
	if w := do(s, "POST", "/api/rescue/upload", body, map[string]string{"X-Bastion": "1"}); w.Code != 401 {
		t.Fatalf("ohne Anmeldung: %d %s", w.Code, w.Body)
	}
	addUser(s, "chef", "passwort-123456")
	tok, _ := rescueLogin(t, s, "chef", "passwort-123456")
	// the body arrives completely and is checked: no archive
	w := do(s, "POST", "/api/rescue/upload", body, map[string]string{"Authorization": "Bearer session:" + tok})
	if w.Code != 400 || !strings.Contains(w.Body.String(), "ZIP- oder tar.gz") {
		t.Fatalf("mit Anmeldung: %d %s", w.Code, w.Body)
	}
	// other requests keep the limit
	if w := do(s, "POST", "/api/rescue/build", body, map[string]string{"Authorization": "Bearer session:" + tok}); w.Code != 413 {
		t.Errorf("andere Anfrage: %d", w.Code)
	}
}

// WinPE starts over PXE only with its boot configuration; the menu must not
// offer it without.
func TestWinPEOverPXE(t *testing.T) {
	s := testServer(t)
	ip := net.IPv4(192, 0, 2, 1).To4()
	put := func(dir, name string) {
		t.Helper()
		os.MkdirAll(s.path(dir), 0o755)
		if err := os.WriteFile(s.path(dir, name), []byte("x"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	put("pxe", "wimboot")
	put("rescue", "winpe.wim")
	if m := s.pxeMenu(ip); strings.Contains(m, "item winpe") {
		t.Error("WinPE ohne BCD und boot.sdi angeboten")
	}
	put("rescue", "winpe-bcd")
	put("rescue", "winpe-boot.sdi")
	m := s.pxeMenu(ip)
	for _, want := range []string{"item winpe", "/winpe-bcd BCD", "/winpe-boot.sdi boot.sdi", "/winpe.wim boot.wim"} {
		if !strings.Contains(m, want) {
			t.Errorf("%q fehlt im Menü:\n%s", want, m)
		}
	}
	if strings.Contains(m, "item linux") {
		t.Error("Linux ohne Kernel angeboten")
	}

	// the upload keeps the small BCD
	var b bytes.Buffer
	zw := zip.NewWriter(&b)
	for name, d := range map[string][]byte{
		rescueManifest:             []byte(`{"kind":"winpe","fingerprint":"` + s.fp + `"}`),
		"winpe.wim":                fakeFile(0, "MSWIM\x00\x00\x00"),
		"bastion-rescue-winpe.iso": fakeFile(0x8001, "CD001"),
		"winpe-bcd":                []byte("regf...."),
		"winpe-boot.sdi":           fakeFile(0, "$SDI0001"),
	} {
		w, _ := zw.Create(name)
		w.Write(d)
	}
	zw.Close()
	archive := filepath.Join(t.TempDir(), "upload.zip")
	os.WriteFile(archive, b.Bytes(), 0o600)
	if _, msg, err := s.installRescueUpload(archive, t.TempDir()); err != nil || !strings.Contains(msg, "winpe-bcd") {
		t.Errorf("Upload: %q %v", msg, err)
	}
}
