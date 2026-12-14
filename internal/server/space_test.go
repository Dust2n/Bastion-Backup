package server

import (
	"bytes"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

func fakeDisk(t *testing.T, free, total int64) {
	t.Helper()
	old := storeFree
	storeFree = func(string) (int64, int64) { return free, total }
	t.Cleanup(func() { storeFree = old })
}

func TestCheckSpace(t *testing.T) {
	s := testServer(t)
	lay := jsonStr(layout.Machine{OS: "windows", Disks: []layout.Disk{
		{Number: 0, System: true, Partitions: []layout.Partition{{Role: layout.RoleSystem, Mount: "C:", Volume: "C:", Used: 100 * layout.GiB}}},
		{Number: 1, Partitions: []layout.Partition{{Role: layout.RoleData, Mount: "F:", Volume: "F:", Used: 300 * layout.GiB}}},
	}})
	s.db.Exec(`INSERT INTO agents(id,hostname,os,layout) VALUES('pc','pc','windows',?)`, lay)
	st, _ := s.storeByID(0)
	full := &proto.BackupParams{Kind: "image"}
	noF := &proto.BackupParams{Kind: "image", SkipVolumes: []string{"F:"}}
	for _, c := range []struct {
		name       string
		free       int64
		bp         *proto.BackupParams
		fail, warn bool
	}{
		{"genug", 500 * layout.GiB, full, false, false},
		{"knapp", 300 * layout.GiB, full, false, true},
		{"zu wenig", 150 * layout.GiB, full, true, false},
		{"F: abgewählt", 150 * layout.GiB, noF, false, false},
		{"inkrementell", 50 * layout.GiB, &proto.BackupParams{Kind: "image", Parent: "x"}, false, false},
		{"Reserve erreicht", 4 * layout.GiB, &proto.BackupParams{Kind: "files"}, true, false},
	} {
		fakeDisk(t, c.free, 1000*layout.GiB) // reserve 20 GiB
		warn, err := s.checkSpace(st, "pc", c.bp)
		if (err != nil) != c.fail || (warn != "") != c.warn {
			t.Errorf("%s: warn=%q err=%v", c.name, warn, err)
		}
	}
}

func TestPutChunkReserve(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled) VALUES('a1','pc1',?,?)`, sha("geheim"), now())
	s.db.Exec(`INSERT INTO jobs(agent_id,type,status,created,started,updated) VALUES('a1','backup','running',?,?,?)`, now(), now(), now())
	put := func(data []byte) *httptest.ResponseRecorder {
		r := httptest.NewRequest("PUT", "/api/agent/chunks/"+repo.Hash(data).String(), bytes.NewReader(repo.Compress(data)))
		r.Header.Set("Authorization", "Bearer agent:a1:geheim")
		w := httptest.NewRecorder()
		s.Handler().ServeHTTP(w, r)
		return w
	}
	fakeDisk(t, 100*layout.GiB, 200*layout.GiB)
	if w := put([]byte("eins")); w.Code != http.StatusNoContent {
		t.Fatalf("genug Platz: %d %s", w.Code, w.Body)
	}
	fakeDisk(t, 4*layout.GiB, 200*layout.GiB)
	if w := put([]byte("zwei")); w.Code != http.StatusInsufficientStorage || !strings.Contains(w.Body.String(), "fast voll") {
		t.Fatalf("Reserve: %d %s", w.Code, w.Body)
	}
	// a chunk the store already has costs no space
	if w := put([]byte("eins")); w.Code != http.StatusNoContent {
		t.Fatalf("vorhandener Chunk: %d", w.Code)
	}
}
