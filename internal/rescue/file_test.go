package rescue

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"bastion/internal/bundle"
	"bastion/internal/repo"
	"bastion/internal/tui"
)

// answers plays the user.
type answers struct {
	ui
	pass string
	row  int
}

func (a answers) password(string, string) (string, bool) { return a.pass, true }
func (a answers) selectRow(string, []string, []string, [][]string, []int) int {
	return a.row
}
func (a answers) menu(string, []string, []tui.Item) int { return -1 }

func TestChooseFile(t *testing.T) {
	dir := t.TempDir()
	os.Mkdir(filepath.Join(dir, "Ordner"), 0o755)
	write := func(name string, snap *repo.Snapshot) {
		f, err := os.Create(filepath.Join(dir, name))
		if err != nil {
			t.Fatal(err)
		}
		defer f.Close()
		w, err := bundle.NewWriter(f, "ein langes Passwort", bundle.InfoOf(snap))
		if err == nil {
			err = w.Finish(snap)
		}
		if err != nil {
			t.Fatal(err)
		}
	}
	vm := &repo.Snapshot{ID: "v", Kind: "vm", Hostname: "HV", Time: time.Now(), Volumes: []repo.Volume{{Key: "VM-A"}, {Key: "VM-B"}}}
	write("a.bastion", vm)
	write("Ordner/b.bastion", &repo.Snapshot{ID: "i", Kind: "image", OS: "plan9", Hostname: "PC", Time: time.Now()})
	write("Ordner/c.bastion", &repo.Snapshot{ID: "f", Kind: "files", Hostname: "PC", Time: time.Now()})
	os.WriteFile(filepath.Join(dir, "fremd.bastion"), []byte("etwas anderes, das nur so heißt"), 0o600)
	files := bundlesIn(dir)
	if len(files) != 3 {
		t.Fatalf("gefunden: %+v", files)
	}
	pick := func(name, pass string, row int) (*session, error) {
		s := &session{}
		var one []bundleFile
		for _, f := range files {
			if strings.HasSuffix(f.path, name) {
				f.disks = []string{"disk7"}
				one = append(one, f, f)
			}
		}
		s.ui = answers{pass: pass, row: row}
		_, err := s.chooseFile(one)
		return s, err
	}
	s, err := pick("a.bastion", "ein langes Passwort", 1)
	if err != nil || !s.fromFile || s.info.Volume != "VM-B" || len(s.fileDisks) != 1 {
		t.Errorf("VM: %v %+v", err, s.info)
	}
	for name, want := range map[string]string{"b.bastion": "Rettungssystem", "c.bastion": "nur Dateien"} {
		if s, err := pick(name, "ein langes Passwort", 0); err == nil || !strings.Contains(err.Error(), want) || s.fromFile {
			t.Errorf("%s: %v", name, err)
		}
	}
	// without knowing the disk of the file no target is safe
	if _, err := (&session{ui: answers{pass: "ein langes Passwort", row: 0}}).chooseFile(files[2:]); err == nil || !strings.Contains(err.Error(), "Datenträger") {
		t.Errorf("unbekannter Datenträger: %v", err)
	}
	if _, err := pick("a.bastion", "falsch", 0); err != bundle.ErrPassphrase {
		t.Errorf("falsches Passwort: %v", err)
	}
	if _, err := (&session{}).chooseFile(nil); err == nil {
		t.Error("ohne Datei kein Hinweis")
	}
}
