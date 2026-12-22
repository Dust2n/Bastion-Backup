package server

import (
	"bytes"
	"crypto/rand"
	"fmt"
	"io"
	"log"
	"net/http/httptest"
	"testing"
	"time"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

func benchServer(b *testing.B, jobType string, params any) (*Server, *repo.Store) {
	s, err := New(Options{DataDir: b.TempDir()}, log.New(io.Discard, "", 0))
	if err != nil {
		b.Fatal(err)
	}
	b.Cleanup(func() { s.waitBackground(time.Minute); s.closeStores(); s.db.Close() })
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash) VALUES('a','PC',?)`, sha("x"))
	tx, _ := s.db.Begin()
	for i := range 5000 { // a year of history
		tx.Exec(`INSERT INTO jobs(agent_id,type,status,params,created) VALUES('a','backup','success','{}',?)`, i)
	}
	tx.Commit()
	s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created) VALUES('a',?,'running',?,?)`, jobType, jsonStr(params), now())
	st, _ := s.storeByID(0)
	return s, st
}

// BenchmarkPutChunk is the server's part of a backup: one block per call.
func BenchmarkPutChunk(b *testing.B) {
	s, _ := benchServer(b, proto.JobBackup, proto.BackupParams{})
	h := s.Handler()
	const n = 1 << 20
	b.SetBytes(n)
	data := make([]byte, n)
	for i := 0; b.Loop(); i++ {
		b.StopTimer()
		rand.Read(data[:n/2])
		id, z := repo.Hash(data), repo.Compress(data)
		b.StartTimer()
		r := httptest.NewRequest("PUT", "/api/agent/chunks/"+id.String(), bytes.NewReader(z))
		r.Header.Set("Authorization", "Bearer agent:a:x")
		w := httptest.NewRecorder()
		h.ServeHTTP(w, r)
		if w.Code != 204 {
			b.Fatal(w.Code, w.Body)
		}
	}
}

// BenchmarkGetChunk is the server's part of a restore.
func BenchmarkGetChunk(b *testing.B) {
	s, st := benchServer(b, proto.JobRestoreFiles, proto.RestoreFilesParams{SnapshotID: "snap"})
	h := s.Handler()
	const n = 1 << 20
	b.SetBytes(n)
	var ids []repo.ID
	data := make([]byte, n)
	for range 64 {
		rand.Read(data[:n/2])
		id, _ := st.Put(data)
		ids = append(ids, id)
	}
	var tree bytes.Buffer
	tw := repo.NewTreeWriter(&tree)
	tw.Write(&repo.Node{Path: "x", Type: repo.TypeFile, Chunks: ids})
	tw.Flush()
	tid, _ := st.Put(tree.Bytes())
	snap := repo.Snapshot{ID: "snap", Volumes: []repo.Volume{{Key: "/", Tree: []repo.ID{tid}}}}
	s.db.Exec(`INSERT INTO snapshots(id,agent_id,data) VALUES('snap','a',?)`, jsonStr(snap))
	for i := 0; b.Loop(); i++ {
		r := httptest.NewRequest("GET", fmt.Sprintf("/api/agent/chunks/%s", ids[i%len(ids)]), nil)
		r.Header.Set("Authorization", "Bearer agent:a:x")
		w := httptest.NewRecorder()
		h.ServeHTTP(w, r)
		if w.Code != 200 {
			b.Fatal(w.Code, w.Body)
		}
	}
}
