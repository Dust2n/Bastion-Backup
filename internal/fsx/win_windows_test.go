//go:build windows

package fsx

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"bastion/internal/repo"
)

func junction(t *testing.T, link, target string) {
	t.Helper()
	if out, err := exec.Command("cmd", "/c", "mklink", "/J", link, target).CombinedOutput(); err != nil {
		t.Fatalf("mklink: %v %s", err, out)
	}
}

// Junctions in the target folder must not redirect a restore, whether they
// were there before or appear while it runs.
func TestWriterRefusesJunctions(t *testing.T) {
	root, outside := t.TempDir(), t.TempDir()
	os.WriteFile(filepath.Join(outside, "f.txt"), []byte("alt"), 0o600)
	junction(t, filepath.Join(root, "docs"), outside)
	w := NewWriter(root)
	defer w.Finish()
	if err := w.Write(&repo.Node{Type: repo.TypeDir}, nil); err != nil {
		t.Fatal(err)
	}
	for _, p := range []string{"docs/f.txt", "docs/neu/f.txt"} {
		if err := w.Write(&repo.Node{Path: p, Type: repo.TypeFile}, nil); err == nil {
			t.Errorf("%s durch die Verknüpfung geschrieben", p)
		}
	}
	for _, p := range []string{"a/b/c.txt", "a/b/d.txt", "Ä/ß.txt"} {
		if err := w.Write(&repo.Node{Path: p, Type: repo.TypeFile}, nil); err != nil {
			t.Errorf("%s: %v", p, err)
		}
	}
	if err := w.Write(&repo.Node{Path: "a/hart.txt", Type: repo.TypeHardlink, Link: "a/b/c.txt"}, nil); err != nil {
		t.Error(err)
	}
	if err := w.Write(&repo.Node{Path: "x.txt", Type: repo.TypeHardlink, Link: "docs/f.txt"}, nil); err == nil {
		t.Error("Hardlink auf Datei hinter der Verknüpfung angelegt")
	}
	// the folder of the last file can not be exchanged while it is in use
	w.Write(&repo.Node{Path: "z/1.txt", Type: repo.TypeFile}, nil)
	if err := os.Rename(filepath.Join(root, "z"), filepath.Join(root, "y")); err == nil {
		t.Error("Ordner während der Wiederherstellung umbenannt")
	}
	// emptied and turned into a junction between two files
	w.Write(&repo.Node{Path: "q", Type: repo.TypeDir}, nil)
	w.Write(&repo.Node{Path: "r/1.txt", Type: repo.TypeFile}, nil)
	os.Remove(filepath.Join(root, "q"))
	junction(t, filepath.Join(root, "q"), outside)
	if err := w.Write(&repo.Node{Path: "q/f.txt", Type: repo.TypeFile}, nil); err == nil {
		t.Error("durch die ausgetauschte Verknüpfung geschrieben")
	}
	if b, _ := os.ReadFile(filepath.Join(outside, "f.txt")); string(b) != "alt" {
		t.Error("Datei außerhalb verändert")
	}
	if e, _ := os.ReadDir(outside); len(e) != 1 {
		t.Errorf("außerhalb angelegt: %v", e)
	}
}
