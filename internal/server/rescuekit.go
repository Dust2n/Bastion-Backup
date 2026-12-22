package server

import (
	"archive/tar"
	"archive/zip"
	"bytes"
	"compress/gzip"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path"
	"path/filepath"
	"strings"
	"time"
)

// Building the rescue systems needs the internet (Windows ADK, Debian
// mirror), which a backup server often does not have. The web UI hands
// out a build kit instead: build script, agent and a wrapper with the
// address and fingerprint of this server. It runs on any PC with internet
// access (not necessarily in the same network) and packs the result
// together with a manifest, which is uploaded here again.

const rescueManifest = "bastion-rescue.json"

type rescueKind struct {
	name     string   // "winpe", "linux"
	required []string // files that must be in the upload
	optional []string // files that may be in it
	magic    map[string]func([]byte) bool
	setting  string // when and with which agent it was built
	platform string // agent folder
}

// winpePXE are the files WinPE needs besides winpe.wim to start with PXE.
var winpePXE = []string{"winpe-bcd", "winpe-boot.sdi"}

var rescueKinds = map[string]rescueKind{
	"winpe": {name: "winpe", required: []string{"winpe.wim", "bastion-rescue-winpe.iso"}, optional: winpePXE,
		magic:   map[string]func([]byte) bool{"winpe.wim": isWIM, "bastion-rescue-winpe.iso": isISO, "winpe-bcd": isBCD, "winpe-boot.sdi": isSDI},
		setting: "rescue_built", platform: "windows-amd64"},
	"linux": {name: "linux", required: []string{"linux-vmlinuz", "linux-initrd.img"}, optional: []string{"bastion-rescue-linux.iso"},
		magic:   map[string]func([]byte) bool{"linux-vmlinuz": isKernel, "linux-initrd.img": isInitrd, "bastion-rescue-linux.iso": isISO},
		setting: "rescue_linux_built", platform: "linux-amd64"},
}

func isWIM(b []byte) bool    { return bytes.HasPrefix(b, []byte("MSWIM\x00\x00\x00")) }
func isBCD(b []byte) bool    { return bytes.HasPrefix(b, []byte("regf")) }
func isSDI(b []byte) bool    { return bytes.HasPrefix(b, []byte("$SDI")) }
func isISO(b []byte) bool    { return len(b) >= 0x8006 && string(b[0x8001:0x8006]) == "CD001" }
func isKernel(b []byte) bool { return len(b) >= 0x206 && string(b[0x202:0x206]) == "HdrS" }
func isInitrd(b []byte) bool {
	return bytes.HasPrefix(b, []byte{0x28, 0xb5, 0x2f, 0xfd}) || bytes.HasPrefix(b, []byte("070701")) || bytes.HasPrefix(b, []byte{0x1f, 0x8b})
}

type rescueManifestT struct {
	Kind        string `json:"kind"`
	Server      string `json:"server"`
	Fingerprint string `json:"fingerprint"`
	Agent       string `json:"agent"`
	Built       string `json:"built"`
	Drivers     bool   `json:"drivers"`
}

// psQuote quotes s for PowerShell.
func psQuote(s string) string { return "'" + strings.ReplaceAll(s, "'", "''") + "'" }

// crlf converts line ends for Windows scripts.
func crlf(s string) []byte {
	return []byte(strings.ReplaceAll(strings.ReplaceAll(s, "\r\n", "\n"), "\n", "\r\n"))
}

const kitWinpeReadme = `Bastion-Rettungssystem (WinPE) bauen
====================================

Für den Bastion-Server %[1]s
Zertifikat (SHA-256) %[2]s
Agent %[3]s

Dieser PC braucht Internet nur für die Installation des Windows ADK. Er muss
den Bastion-Server nicht erreichen.

1. Windows ADK und das WinPE-Add-on installieren:
   https://learn.microsoft.com/windows-hardware/get-started/adk-install
2. Optional: Treiber (z. B. VirtIO oder RAID/NVMe) als entpackte .inf-Ordner
   in den Ordner "treiber" legen.
3. "bauen.cmd" mit Rechtsklick "Als Administrator ausführen".
   Das dauert etwa 10 bis 20 Minuten.
4. Die Datei "bastion-rescue-winpe-upload.zip" auf den Rechner mit Zugriff
   auf die Bastion-Weboberfläche bringen (z. B. per USB-Stick) und unter
   Verwaltung → Rettungssysteme → "Rettungssystem hochladen" auswählen.

Die ZIP-Datei gehört nur zu diesem Bastion-Server. Ein anderer Server lehnt
sie ab.
`

const kitWinpeCmd = `@echo off
net session >nul 2>&1
if errorlevel 1 (
  echo Bitte mit Rechtsklick "Als Administrator ausfuehren" starten.
  pause
  exit /b 1
)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0bauen.ps1"
pause
`

const kitWinpePs1 = `$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$server = %[1]s
$fingerprint = %[2]s
$agentVersion = %[3]s
$out = Join-Path $here 'ergebnis'
$zip = Join-Path $here 'bastion-rescue-winpe-upload.zip'
Remove-Item -Recurse -Force $out, $zip -ErrorAction SilentlyContinue
$buildArgs = @{ Server = $server; Fingerprint = $fingerprint; Agent = (Join-Path $here 'bastion-agent.exe'); Out = $out }
$drivers = Join-Path $here 'treiber'
$withDrivers = $false
if ((Test-Path $drivers) -and (Get-ChildItem $drivers -Recurse -Filter *.inf)) {
    $buildArgs.Drivers = $drivers
    $withDrivers = $true
}
& (Join-Path $here 'build.ps1') @buildArgs
[ordered]@{ kind = 'winpe'; server = $server; fingerprint = $fingerprint; agent = $agentVersion
    built = (Get-Date).ToUniversalTime().ToString('o'); drivers = $withDrivers } |
    ConvertTo-Json | Set-Content (Join-Path $out '` + rescueManifest + `') -Encoding ascii
Write-Host "Packe $zip"
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory($out, $zip, [System.IO.Compression.CompressionLevel]::Fastest, $false)
Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
Write-Host ""
Write-Host "Fertig: $zip"
Write-Host "In der Bastion-Weboberflaeche unter Verwaltung -> Rettungssysteme hochladen."
`

const kitLinuxReadme = `Bastion-Rettungssystem (Linux) bauen
====================================

Für den Bastion-Server %[1]s
Zertifikat (SHA-256) %[2]s
Agent %[3]s

Auf einem Debian- oder Ubuntu-PC mit Internet (für die Pakete). Er muss den
Bastion-Server nicht erreichen.

1. Werkzeuge installieren:
   sudo apt install debootstrap cpio zstd grub-pc-bin grub-efi-amd64-bin xorriso mtools
2. Bauen (etwa 5 bis 15 Minuten):
   sudo bash bauen.sh
3. Die Datei "bastion-rescue-linux-upload.tar.gz" auf den Rechner mit Zugriff
   auf die Bastion-Weboberfläche bringen (z. B. per USB-Stick) und unter
   Verwaltung → Rettungssysteme → "Rettungssystem hochladen" auswählen.

Die Datei gehört nur zu diesem Bastion-Server. Ein anderer Server lehnt sie ab.
`

const kitLinuxSh = `#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
SERVER=%[1]s
FP=%[2]s
AGENT_VERSION=%[3]s
rm -rf ergebnis bastion-rescue-linux-upload.tar.gz
chmod 755 bastion-agent build.sh
bash ./build.sh --server "$SERVER" --fingerprint "$FP" --agent ./bastion-agent --out ./ergebnis
printf '{"kind":"linux","server":"%%s","fingerprint":"%%s","agent":"%%s","built":"%%s"}\n' \
  "$SERVER" "$FP" "$AGENT_VERSION" "$(date -u +%%Y-%%m-%%dT%%H:%%M:%%SZ)" > ergebnis/` + rescueManifest + `
tar -C ergebnis -czf bastion-rescue-linux-upload.tar.gz .
rm -rf ergebnis
echo
echo "Fertig: $(pwd)/bastion-rescue-linux-upload.tar.gz"
echo "In der Bastion-Weboberfläche unter Verwaltung → Rettungssysteme hochladen."
`

type kitFile struct {
	name string
	mode int64
	data []byte // or
	src  string
}

// rescueKit lists the files of the build kit for kind.
func (s *Server) rescueKit(kind string) ([]kitFile, string, error) {
	k, ok := rescueKinds[kind]
	if !ok {
		return nil, "", errors.New("unbekanntes Rettungssystem")
	}
	agentDir := s.path("agents", k.platform)
	ver, err := os.ReadFile(filepath.Join(agentDir, "VERSION"))
	if err != nil {
		return nil, "", fmt.Errorf("kein Agent unter agents/%s bereitgestellt", k.platform)
	}
	v := string(bytesTrim(ver))
	server, fp := s.PublicURL(), s.fp
	scripts := filepath.Join(appDir(), "rescue")
	switch kind {
	case "winpe":
		files := []kitFile{
			{name: "LIESMICH.txt", data: crlf(fmt.Sprintf(kitWinpeReadme, server, fp, v))},
			{name: "bauen.cmd", data: crlf(kitWinpeCmd)},
			{name: "bauen.ps1", data: append([]byte("\ufeff"), crlf(fmt.Sprintf(kitWinpePs1, psQuote(server), psQuote(fp), psQuote(v)))...)},
			{name: "build.ps1", src: filepath.Join(scripts, "winpe", "build.ps1")},
			{name: "winpe.jpg", src: filepath.Join(scripts, "winpe", "winpe.jpg")},
			{name: "bastion-agent.exe", src: filepath.Join(agentDir, "bastion-agent.exe")},
			{name: "treiber/", mode: 0o755},
		}
		return files, "bastion-rescue-kit-winpe.zip", nil
	default:
		files := []kitFile{
			{name: "LIESMICH.txt", data: []byte(fmt.Sprintf(kitLinuxReadme, server, fp, v))},
			{name: "bauen.sh", mode: 0o755, data: []byte(fmt.Sprintf(kitLinuxSh, shellQuote(server), shellQuote(fp), shellQuote(v)))},
			{name: "build.sh", mode: 0o755, src: filepath.Join(scripts, "linux", "build.sh")},
			{name: "bastion-agent", mode: 0o755, src: filepath.Join(agentDir, "bastion-agent")},
		}
		return files, "bastion-rescue-kit-linux.tar.gz", nil
	}
}

func (s *Server) handleRescueKit(w http.ResponseWriter, r *http.Request, u *user) {
	files, name, err := s.rescueKit(r.PathValue("kind"))
	if err != nil {
		httpErr(w, 400, "%v", err)
		return
	}
	for _, f := range files {
		if f.src != "" {
			if _, err := os.Stat(f.src); err != nil {
				httpErr(w, 500, "%s fehlt auf dem Server (%s)", f.name, f.src)
				return
			}
		}
	}
	s.audit(u.Name, "rescue_kit", name)
	w.Header().Set("Content-Disposition", "attachment; filename="+name)
	dir := strings.TrimSuffix(strings.TrimSuffix(name, ".zip"), ".tar.gz") + "/"
	mtime := time.Now()
	open := func(f kitFile) (io.ReadCloser, int64, error) {
		if f.src == "" {
			return io.NopCloser(bytes.NewReader(f.data)), int64(len(f.data)), nil
		}
		fh, err := os.Open(f.src)
		if err != nil {
			return nil, 0, err
		}
		fi, err := fh.Stat()
		if err != nil {
			fh.Close()
			return nil, 0, err
		}
		return fh, fi.Size(), nil
	}
	if strings.HasSuffix(name, ".zip") {
		w.Header().Set("Content-Type", "application/zip")
		zw := zip.NewWriter(w)
		for _, f := range files {
			hdr := &zip.FileHeader{Name: dir + f.name, Method: zip.Deflate, Modified: mtime}
			if strings.HasSuffix(f.name, "/") {
				hdr.Method = zip.Store
				zw.CreateHeader(hdr)
				continue
			}
			rc, _, err := open(f)
			if err != nil {
				s.log.Printf("Build-Paket: %v", err)
				return
			}
			out, err := zw.CreateHeader(hdr)
			if err == nil {
				_, err = io.Copy(out, rc)
			}
			rc.Close()
			if err != nil {
				return
			}
		}
		zw.Close()
		return
	}
	w.Header().Set("Content-Type", "application/gzip")
	gz := gzip.NewWriter(w)
	tw := tar.NewWriter(gz)
	tw.WriteHeader(&tar.Header{Typeflag: tar.TypeDir, Name: dir, Mode: 0o755, ModTime: mtime})
	for _, f := range files {
		rc, size, err := open(f)
		if err != nil {
			s.log.Printf("Build-Paket: %v", err)
			return
		}
		mode := f.mode
		if mode == 0 {
			mode = 0o644
		}
		err = tw.WriteHeader(&tar.Header{Typeflag: tar.TypeReg, Name: dir + f.name, Mode: mode, Size: size, ModTime: mtime})
		if err == nil {
			_, err = io.CopyN(tw, rc, size)
		}
		rc.Close()
		if err != nil {
			return
		}
	}
	tw.Close()
	gz.Close()
}

// maxRescueUpload limits an upload (WinPE ZIP: about 1 GB).
const maxRescueUpload = 8 << 30

// handleRescueUpload takes the ZIP or tar.gz made by a build kit as the
// request body, checks it and publishes the rescue system.
func (s *Server) handleRescueUpload(w http.ResponseWriter, r *http.Request, u *user) {
	tmpDir, err := os.MkdirTemp(s.path("cache"), "rescue-upload-")
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	defer os.RemoveAll(tmpDir)
	archive := filepath.Join(tmpDir, "upload")
	f, err := os.Create(archive)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	_, err = io.Copy(f, http.MaxBytesReader(w, r.Body, maxRescueUpload))
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err != nil {
		httpErr(w, 400, "Upload abgebrochen: %v", err)
		return
	}
	m, msg, err := s.installRescueUpload(archive, filepath.Join(tmpDir, "x"))
	if err != nil {
		s.audit(u.Name, "rescue_upload", "abgelehnt: "+err.Error())
		httpErr(w, 400, "%v", err)
		return
	}
	s.audit(u.Name, "rescue_upload", fmt.Sprintf("%s, Agent %s, gebaut %s", m.Kind, m.Agent, m.Built))
	writeJSON(w, map[string]any{"ok": msg, "kind": m.Kind})
}

// installRescueUpload unpacks archive into dir, checks it and publishes it.
func (s *Server) installRescueUpload(archive, dir string) (*rescueManifestT, string, error) {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, "", err
	}
	if err := unpackRescue(archive, dir); err != nil {
		return nil, "", err
	}
	b, err := os.ReadFile(filepath.Join(dir, rescueManifest))
	if err != nil {
		return nil, "", errors.New("keine Datei aus einem Bastion-Build-Paket (" + rescueManifest + " fehlt): das Build-Paket hier herunterladen und damit bauen")
	}
	var m rescueManifestT
	if err := json.Unmarshal(b, &m); err != nil {
		return nil, "", fmt.Errorf("%s ungültig: %v", rescueManifest, err)
	}
	k, ok := rescueKinds[m.Kind]
	if !ok {
		return nil, "", fmt.Errorf("unbekanntes Rettungssystem %q", m.Kind)
	}
	if !strings.EqualFold(m.Fingerprint, s.fp) {
		return nil, "", errors.New("das Rettungssystem wurde für einen anderen Bastion-Server gebaut (anderes Zertifikat): das Build-Paket dieses Servers verwenden")
	}
	var notes []string
	if m.Server != s.PublicURL() {
		notes = append(notes, fmt.Sprintf("Achtung: gebaut für die Server-Adresse %s, eingestellt ist jetzt %s. Mit dem aktuellen Build-Paket neu bauen", m.Server, s.PublicURL()))
	}
	for _, name := range append(append([]string{}, k.required...), k.optional...) {
		p := filepath.Join(dir, name)
		fi, err := os.Stat(p)
		if err != nil {
			if contains(k.required, name) {
				return nil, "", fmt.Errorf("%s fehlt im Upload", name)
			}
			continue
		}
		if fi.Size() < 1<<20 && name != "winpe-bcd" { // the BCD has only some KB
			return nil, "", fmt.Errorf("%s ist unvollständig (%d Bytes)", name, fi.Size())
		}
		head := make([]byte, 0x8010)
		fh, err := os.Open(p)
		if err != nil {
			return nil, "", err
		}
		n, _ := io.ReadFull(fh, head)
		fh.Close()
		if !k.magic[name](head[:n]) {
			return nil, "", fmt.Errorf("%s hat nicht das erwartete Format", name)
		}
	}
	// publish: the new files are put next to the old ones first, then
	// swapped; a file of the old state that the upload lacks is removed
	var published, stale []string
	for _, name := range append(append([]string{}, k.required...), k.optional...) {
		src := filepath.Join(dir, name)
		dst := s.path("rescue", name)
		if _, err := os.Stat(src); err != nil {
			stale = append(stale, name)
			continue
		}
		if err := os.Rename(src, dst+".new"); err != nil {
			if err = copyFileAtomic(src, dst+".new", 0o644); err != nil {
				return nil, "", err
			}
		}
		os.Chmod(dst+".new", 0o644)
		published = append(published, name)
	}
	for _, name := range published {
		dst := s.path("rescue", name)
		if err := os.Rename(dst+".new", dst); err != nil {
			return nil, "", fmt.Errorf("%s veröffentlichen: %v", name, err)
		}
	}
	for _, name := range stale {
		if os.Remove(s.path("rescue", name)) == nil {
			notes = append(notes, name+" entfernt (nicht im Upload, gehörte zum alten Stand)")
		}
	}
	built := map[string]any{"time": now(), "agent": m.Agent, "source": "upload", "built": m.Built, "drivers": m.Drivers}
	if t, err := time.Parse(time.RFC3339, m.Built); err == nil {
		built["time"] = t.Unix()
	}
	s.setSetting(k.setting, jsonStr(built))
	msg := "Rettungssystem bereitgestellt: " + strings.Join(published, ", ")
	if len(notes) > 0 {
		msg += " · " + strings.Join(notes, " · ")
	}
	return &m, msg, nil
}

func contains(list []string, v string) bool {
	for _, x := range list {
		if x == v {
			return true
		}
	}
	return false
}

// unpackRescue extracts the known files of a ZIP or tar.gz into dir; the
// archive may hold them in a folder.
func unpackRescue(archive, dir string) error {
	f, err := os.Open(archive)
	if err != nil {
		return err
	}
	defer f.Close()
	head := make([]byte, 4)
	io.ReadFull(f, head)
	f.Seek(0, io.SeekStart)
	allowed := map[string]bool{rescueManifest: true}
	for _, k := range rescueKinds {
		for _, n := range append(append([]string{}, k.required...), k.optional...) {
			allowed[n] = true
		}
	}
	write := func(name string, r io.Reader) error {
		base := path.Base(strings.ReplaceAll(name, `\`, "/"))
		if !allowed[base] {
			return nil
		}
		out, err := os.OpenFile(filepath.Join(dir, base), os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
		if err != nil {
			if os.IsExist(err) {
				return fmt.Errorf("%s ist mehrfach im Upload", base)
			}
			return err
		}
		_, err = io.Copy(out, io.LimitReader(r, maxRescueUpload))
		if cerr := out.Close(); err == nil {
			err = cerr
		}
		return err
	}
	switch {
	case bytes.Equal(head, []byte("PK\x03\x04")):
		fi, err := f.Stat()
		if err != nil {
			return err
		}
		zr, err := zip.NewReader(f, fi.Size())
		if err != nil {
			return fmt.Errorf("ZIP-Datei beschädigt: %v", err)
		}
		for _, e := range zr.File {
			if e.FileInfo().IsDir() {
				continue
			}
			rc, err := e.Open()
			if err != nil {
				return err
			}
			err = write(e.Name, rc)
			rc.Close()
			if err != nil {
				return fmt.Errorf("%s entpacken: %w", e.Name, err)
			}
		}
		return nil
	case head[0] == 0x1f && head[1] == 0x8b:
		gz, err := gzip.NewReader(f)
		if err != nil {
			return err
		}
		tr := tar.NewReader(gz)
		for {
			h, err := tr.Next()
			if err == io.EOF {
				return nil
			}
			if err != nil {
				return fmt.Errorf("Archiv beschädigt: %v", err)
			}
			if h.Typeflag != tar.TypeReg {
				continue
			}
			if err := write(h.Name, tr); err != nil {
				return fmt.Errorf("%s entpacken: %w", h.Name, err)
			}
		}
	default:
		return errors.New("erwartet wird die ZIP- oder tar.gz-Datei aus dem Build-Paket")
	}
}
