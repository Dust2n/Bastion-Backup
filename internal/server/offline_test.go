package server

import (
	"context"
	"io"
	"log"
	"os"
	"path/filepath"
	"testing"
	"time"

	"bastion/internal/agent"
)

// A machine without a connection backs itself up into a file, and the
// server takes the file over.
func TestOfflineBackup(t *testing.T) {
	src, usb := t.TempDir(), t.TempDir()
	big := make([]byte, 3<<20)
	for i := range big {
		big[i] = byte(i * i >> 7)
	}
	os.WriteFile(filepath.Join(src, "gross.bin"), big, 0o644)
	os.WriteFile(filepath.Join(src, "klein.txt"), []byte("hallo"), 0o644)
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	quiet := log.New(io.Discard, "", 0)
	if _, err := agent.BackupToFile(ctx, usb, "kurz", []string{src}, quiet, nil); err == nil {
		t.Error("kurzes Passwort angenommen")
	}
	if left, _ := os.ReadDir(usb); len(left) != 0 {
		t.Errorf("Rest nach einem Fehler: %v", left)
	}
	file, err := agent.BackupToFile(ctx, usb, filePass, []string{src}, quiet, nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := agent.CheckFile(file, filePass, nil); err != nil {
		t.Fatal(err)
	}
	s := testServer(t)
	anna := signedIn(t, s, "anna", "admin", 9)
	data, _ := os.ReadFile(file)
	want(t, upload(s, "anna", "", filePass, data), 200, "")
	snaps := s.querySnapshots("", nil, 10)
	host, _ := os.Hostname()
	if len(snaps) != 1 || snaps[0].Hostname != host || snaps[0].Files != 2 {
		t.Fatalf("Sicherungen: %+v", snaps)
	}
	snap, _ := s.loadSnapshot(snaps[0].ID)
	w := anna("GET", "snapshots/"+snap.ID+"/download?path=gross.bin&vol="+urlEscape(snap.Volumes[0].Key), "")
	if w.Body.String() != string(big) {
		t.Errorf("Datei nach dem Import: %d, %d Bytes", w.Code, w.Body.Len())
	}
}
