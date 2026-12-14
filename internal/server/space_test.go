package server

import (
	"bytes"
	"encoding/json"
	"fmt"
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

func TestSpaceVerdict(t *testing.T) {
	const G = layout.GiB
	for _, c := range []struct {
		name             string
		free, need       int64
		full, fail, warn bool
	}{
		{"genug", 500 * G, 400 * G, true, false, false},
		{"knapp", 300 * G, 400 * G, true, false, true},
		{"zu wenig", 150 * G, 400 * G, true, true, false},
		{"inkrementell", 50 * G, 400 * G, false, false, false},
		{"Reserve erreicht", 4 * G, 0, false, true, false},
	} {
		v := spaceVerdict(c.free, 20*G, c.need, c.full)
		if (v.Error != "") != c.fail || (v.Warning != "") != c.warn {
			t.Errorf("%s: %+v", c.name, v)
		}
	}
}

// The agent asks right before reading, with the size it measured then.
func TestSpaceEndpoint(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled) VALUES('a1','pc1',?,?)`, sha("geheim"), now())
	res, _ := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,created,started,updated) VALUES('a1','backup','running',?,?,?)`, now(), now(), now())
	id, _ := res.LastInsertId()
	ask := func(req proto.SpaceRequest) (int, proto.SpaceReply) {
		r := httptest.NewRequest("POST", fmt.Sprintf("/api/agent/jobs/%d/space", id), strings.NewReader(jsonStr(req)))
		r.Header.Set("Authorization", "Bearer agent:a1:geheim")
		w := httptest.NewRecorder()
		s.Handler().ServeHTTP(w, r)
		var v proto.SpaceReply
		json.Unmarshal(w.Body.Bytes(), &v)
		return w.Code, v
	}
	fakeDisk(t, 300*layout.GiB, 1000*layout.GiB)
	if code, v := ask(proto.SpaceRequest{Need: 200 * layout.GiB, Full: true}); code != 200 || v.Error != "" || v.Warning != "" {
		t.Errorf("passt: %d %+v", code, v)
	}
	if code, v := ask(proto.SpaceRequest{Need: 700 * layout.GiB, Full: true}); code != 200 || v.Error == "" {
		t.Errorf("passt nicht: %d %+v", code, v)
	}
	st, _ := s.storeByID(0)
	if checkReserve(st) != nil {
		t.Error("Reserve bei 300 GiB frei")
	}
	fakeDisk(t, 10*layout.GiB, 1000*layout.GiB)
	if checkReserve(st) == nil {
		t.Error("Reserve nicht erkannt")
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
