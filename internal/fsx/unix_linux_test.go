//go:build linux

package fsx

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"golang.org/x/sys/unix"

	"bastion/internal/repo"
)

func write(t *testing.T, w *Writer, n *repo.Node, data string) error {
	t.Helper()
	n.UID, n.GID = uint32(os.Getuid()), uint32(os.Getgid())
	if n.Mode == 0 {
		n.Mode = 0o755
	}
	return w.Write(n, strings.NewReader(data))
}

// Links that already exist in the target folder must not redirect a restore.
func TestWriterRefusesExistingLinks(t *testing.T) {
	root, outside := t.TempDir(), t.TempDir()
	if err := os.Symlink(outside, filepath.Join(root, "docs")); err != nil {
		t.Fatal(err)
	}
	w := NewWriter(root)
	write(t, w, &repo.Node{Type: repo.TypeDir}, "")
	if err := write(t, w, &repo.Node{Path: "docs", Type: repo.TypeDir, Mode: 0o777}, ""); err == nil {
		t.Error("Ordner auf vorhandener Verknüpfung angenommen")
	}
	for _, n := range []*repo.Node{
		{Path: "docs/evil", Type: repo.TypeFile},
		{Path: "docs/sub/evil", Type: repo.TypeFile},
		{Path: "docs/l", Type: repo.TypeSymlink, Link: "x"},
	} {
		if err := write(t, w, n, "x"); err == nil {
			t.Errorf("%s durch die Verknüpfung geschrieben", n.Path)
		}
	}
	if e, _ := os.ReadDir(outside); len(e) != 0 {
		t.Errorf("außerhalb geschrieben: %v", e)
	}
	if err := write(t, w, &repo.Node{Path: "a/b/c.txt", Type: repo.TypeFile, Mode: 0o644}, "ok"); err != nil {
		t.Fatal(err)
	}
	// a planted link in place of the temporary file
	victim := filepath.Join(outside, "victim")
	os.WriteFile(victim, []byte("alt"), 0o600)
	os.Symlink(victim, filepath.Join(root, "f.bastion-tmp"))
	if err := write(t, w, &repo.Node{Path: "f", Type: repo.TypeFile}, "neu"); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(victim); string(b) != "alt" {
		t.Error("durch die temporäre Datei nach außen geschrieben")
	}
	if err := write(t, w, &repo.Node{Path: "a/hart", Type: repo.TypeHardlink, Link: "a/b/c.txt"}, ""); err != nil {
		t.Error(err)
	}
	if err := w.Finish(); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(filepath.Join(root, "a/hart")); string(b) != "ok" {
		t.Error("Hardlink fehlt")
	}
}

// A tree with a link and then a folder of the same path must not change the
// mode of what the link points to.
func TestWriterChmodDoesNotFollow(t *testing.T) {
	root := t.TempDir()
	victim := filepath.Join(t.TempDir(), "victim")
	os.WriteFile(victim, nil, 0o600)
	w := NewWriter(root)
	write(t, w, &repo.Node{Path: "x", Type: repo.TypeSymlink, Link: victim}, "")
	if err := write(t, w, &repo.Node{Path: "x", Type: repo.TypeDir, Mode: 0o4777}, ""); err == nil {
		t.Error("Ordner auf Verknüpfung angenommen")
	}
	chmod(filepath.Join(root, "x"), 0o777)
	if st, _ := os.Stat(victim); st.Mode().Perm() != 0o600 {
		t.Errorf("Modus geändert: %v", st.Mode())
	}
}

func TestWriterRestricted(t *testing.T) {
	for _, restricted := range []bool{false, true} {
		root := t.TempDir()
		os.Chmod(root, 0o700)
		w := NewWriter(root)
		w.Restricted = restricted
		write(t, w, &repo.Node{Type: repo.TypeDir, Mode: 0o777}, "")
		if err := write(t, w, &repo.Node{Path: "su", Type: repo.TypeFile, Mode: 0o4755}, "x"); err != nil {
			t.Fatal(err)
		}
		w.Finish()
		var st unix.Stat_t
		unix.Stat(filepath.Join(root, "su"), &st)
		if got := st.Mode&unix.S_ISUID != 0; got == restricted {
			t.Errorf("restricted=%v: setuid=%v", restricted, got)
		}
		if st, _ := os.Stat(root); (st.Mode().Perm() == 0o777) == restricted {
			t.Errorf("restricted=%v: Modus des Zielordners %v", restricted, st.Mode())
		}
		if restricted {
			if err := write(t, w, &repo.Node{Path: "sda", Type: repo.TypeBlock, Rdev: 2048}, ""); err == nil {
				t.Error("Gerätedatei angelegt")
			}
		}
	}
}
