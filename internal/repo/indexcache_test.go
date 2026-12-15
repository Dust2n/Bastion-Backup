package repo

import (
	"bytes"
	"crypto/rand"
	"os"
	"testing"
)

func openAt(t *testing.T, dir string, key []byte) *Store {
	t.Helper()
	s, err := Open(dir, key)
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func TestIndexCache(t *testing.T) {
	dir, key := t.TempDir(), make([]byte, 32)
	rand.Read(key)
	s := openAt(t, dir, key)
	s.PackSize = 4096 // several packs
	var ids []ID
	var data [][]byte
	for i := 0; i < 40; i++ {
		b := make([]byte, 700)
		rand.Read(b)
		id, err := s.Put(b)
		if err != nil {
			t.Fatal(err)
		}
		ids, data = append(ids, id), append(data, b)
	}
	if err := s.Delete(ids[3]); err != nil {
		t.Fatal(err)
	}
	s.Close()
	full := openAt(t, dir, key) // reads the index files
	wantChunks, wantBytes := full.Stats()
	full.Close()
	if err := full.SaveIndexCache(); err != nil {
		t.Fatal(err)
	}
	if len(full.packs) < 3 {
		t.Fatalf("nur %d Packs", len(full.packs))
	}

	// the index files are not read when the cache is there
	os.Rename(dir+"/packs", dir+"/packs-x")
	os.MkdirAll(dir+"/packs", 0o700)
	var gone packID
	for p := range full.packs {
		gone = p
		break
	}
	for p := range full.packs {
		h := p.String()
		os.MkdirAll(dir+"/packs/"+h[:2], 0o700)
		b, _ := os.ReadFile(dir + "/packs-x/" + h[:2] + "/" + h + ".pack")
		if p != gone { // one pack removed by hand: skipped
			os.WriteFile(full.packPath(p), b, 0o600)
		}
	}
	c := openAt(t, dir, key)
	if _, err := os.Stat(c.indexCachePath()); !os.IsNotExist(err) {
		t.Error("Cache nach dem Start nicht entfernt")
	}
	n, _ := c.Stats()
	if want := wantChunks - int64(countIn(full, gone)); n != want {
		t.Fatalf("aus dem Cache %d Chunks, erwartet %d", n, want)
	}
	for i, id := range ids {
		l, ok := full.idx[id]
		if i == 3 || (ok && l.pack == gone) {
			if c.Has(id) {
				t.Errorf("Chunk %d noch vorhanden", i)
			}
			continue
		}
		if got, err := c.Get(id); err != nil || !bytes.Equal(got, data[i]) {
			t.Fatalf("Chunk %d: %v", i, err)
		}
	}
	c.Close()

	// without cache (crash): index files again, same result as before
	os.RemoveAll(dir + "/packs")
	os.Rename(dir+"/packs-x", dir+"/packs")
	again := openAt(t, dir, key)
	if n, b := again.Stats(); n != wantChunks || b != wantBytes {
		t.Fatalf("ohne Cache %d/%d, erwartet %d/%d", n, b, wantChunks, wantBytes)
	}
	// a pack written after the cache is read from its index file
	again.SaveIndexCache()
	again.PackSize = 4096
	extra := make([]byte, 5000)
	rand.Read(extra)
	xid, _ := again.Put(extra)
	again.Close()
	last := openAt(t, dir, key)
	if got, err := last.Get(xid); err != nil || !bytes.Equal(got, extra) {
		t.Fatalf("neues Pack fehlt: %v", err)
	}
	last.Close()
	// a damaged cache is ignored
	os.WriteFile(last.indexCachePath(), []byte("BIC1kaputt-----"), 0o600)
	if n, _ := openAt(t, dir, key).Stats(); n != wantChunks+1 {
		t.Fatalf("beschädigter Cache: %d", n)
	}
}

func countIn(s *Store, p packID) int {
	n := 0
	for _, l := range s.idx {
		if l.pack == p {
			n++
		}
	}
	return n
}
