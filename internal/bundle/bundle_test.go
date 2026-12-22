package bundle

import (
	"bytes"
	"context"
	"errors"
	"math/rand"
	"os"
	"path/filepath"
	"testing"
	"time"

	"bastion/internal/repo"
)

const pass = "ein langes Passwort"

// sample writes a file backup with one file of several chunks.
func sample(t *testing.T) (string, map[repo.ID][]byte) {
	t.Helper()
	data := map[repo.ID][]byte{}
	put := func(b []byte) repo.ID { id := repo.Hash(b); data[id] = b; return id }
	n := &repo.Node{Path: "a.bin", Type: repo.TypeFile}
	for i := 0; i < 5; i++ {
		b := make([]byte, 100<<10)
		rand.New(rand.NewSource(int64(i))).Read(b)
		n.Chunks = append(n.Chunks, put(b))
	}
	var tree bytes.Buffer
	tw := repo.NewTreeWriter(&tree)
	tw.Write(n)
	tw.Flush()
	snap := &repo.Snapshot{ID: "s1", Hostname: "PC/1", OS: "linux", Kind: "files", Time: time.Unix(1.7e9, 0),
		Volumes: []repo.Volume{{Key: "/srv", Tree: []repo.ID{put(tree.Bytes())}, Bytes: 500 << 10}}}
	p := filepath.Join(t.TempDir(), "x"+Ext)
	f, err := os.Create(p)
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	w, err := NewWriter(f, pass, InfoOf(snap))
	if err != nil {
		t.Fatal(err)
	}
	for id, b := range data {
		for i := 0; i < 2; i++ { // the second one is skipped
			if err := w.Put(id, repo.Compress(b)); err != nil {
				t.Fatal(err)
			}
		}
	}
	if err := w.Finish(snap); err != nil {
		t.Fatal(err)
	}
	return p, data
}

func TestBundle(t *testing.T) {
	p, data := sample(t)
	r, err := Open(p, pass)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if r.Snapshot.ID != "s1" || r.Info.Bytes != 500<<10 || len(r.index) != len(data) {
		t.Fatalf("Inhalt: %+v, %d Blöcke", r.Info, len(r.index))
	}
	if n := r.Info.FileName(); n[:5] != "PC_1_" {
		t.Errorf("Dateiname %q", n)
	}
	if err := r.Verify(nil); err != nil {
		t.Error(err)
	}
	c := r.Client("")
	for id, b := range data {
		if got, err := c.GetChunk(context.Background(), id); err != nil || !bytes.Equal(got, b) {
			t.Fatalf("Block %s: %v", id, err)
		}
	}
	if _, err := Open(p, "falsches Passwort"); !errors.Is(err, ErrPassphrase) {
		t.Errorf("falsches Passwort: %v", err)
	}
	if _, err := NewWriter(&bytes.Buffer{}, "kurz", Info{}); err == nil {
		t.Error("kurzes Passwort angenommen")
	}
}

func scan(b []byte) error {
	s, err := NewScanner(bytes.NewReader(b), pass)
	if err == nil {
		_, err = s.Chunks(func(repo.ID, []byte) error { return nil })
	}
	return err
}

func TestBundleDamaged(t *testing.T) {
	p, _ := sample(t)
	full, _ := os.ReadFile(p)
	if err := scan(full); err != nil {
		t.Fatal(err)
	}
	if err := scan([]byte("PK\x03\x04 etwas ganz anderes")); !errors.Is(err, ErrNoBundle) {
		t.Errorf("fremde Datei: %v", err)
	}
	// cut off anywhere: never accepted, by neither way of reading
	for _, n := range []int{headSize + 3, len(full) / 2, len(full) - tailSize - 1, len(full) - 1} {
		if err := scan(full[:n]); !errors.Is(err, ErrIncomplete) {
			t.Errorf("abgeschnitten bei %d: %v", n, err)
		}
		os.WriteFile(p, full[:n], 0o600)
		if r, err := Open(p, pass); err == nil {
			r.Close()
			t.Errorf("abgeschnitten bei %d geöffnet", n)
		}
	}
	bad := bytes.Clone(full)
	bad[len(bad)/2] ^= 1
	if scan(bad) == nil {
		t.Error("veränderte Datei angenommen")
	}
}

func TestMain(m *testing.M) {
	cost = 1 << 10
	os.Exit(m.Run())
}
