package server

import (
	"bytes"
	"io"
	"log"
	"os"
	"path/filepath"
	"testing"
	"time"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

func testServer(t *testing.T) *Server {
	t.Helper()
	s, err := New(Options{DataDir: t.TempDir(), Listen: ":0"}, log.New(io.Discard, "", 0))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		// background tasks (index, checks) still write into the data
		// directory, and Windows deletes no open files
		if !s.waitBackground(30 * time.Second) {
			t.Error("Hintergrundaufgaben laufen nach 30 s noch")
		}
		s.closeStores()
		s.db.Close()
	})
	return s
}

// addSnapshot stores a small one-volume backup in a storage.
func addSnapshot(t *testing.T, s *Server, id string, planID, storage int64, content []byte) {
	t.Helper()
	st, err := s.storeByID(storage)
	if err != nil {
		t.Fatal(err)
	}
	fid, _ := st.Put(content)
	var tree bytes.Buffer
	tw := repo.NewTreeWriter(&tree)
	tw.Write(&repo.Node{Path: "", Type: repo.TypeDir})
	tw.Write(&repo.Node{Path: "daten", Type: repo.TypeDir})
	tw.Write(&repo.Node{Path: "daten/a.txt", Type: repo.TypeFile, Size: int64(len(content)), Chunks: []repo.ID{fid}})
	tw.Flush()
	tid, _ := st.Put(tree.Bytes())
	snap := repo.Snapshot{ID: id, AgentID: "a1", PlanID: planID, Kind: "files", Time: time.Now(),
		Volumes: []repo.Volume{{Key: "D:", Root: `D:\`, Tree: []repo.ID{tid}, Files: 1, Bytes: int64(len(content))}}}
	if _, err := s.db.Exec(`INSERT INTO snapshots(id,agent_id,plan_id,time,kind,files,bytes,new_bytes,data,storage_id) VALUES(?,?,?,?,?,?,?,?,?,?)`,
		id, "a1", planID, snap.Time.Unix(), "files", 1, len(content), 0, jsonStr(snap), storage); err != nil {
		t.Fatal(err)
	}
}

func TestStoragesAndMove(t *testing.T) {
	s := testServer(t)
	def := s.defaultStorage()
	if def == 0 {
		t.Fatal("no default storage created")
	}
	// second storage
	dir := filepath.Join(t.TempDir(), "ziel")
	if err := probeWritable(dir); err != nil {
		t.Fatal(err)
	}
	res, _ := s.db.Exec(`INSERT INTO storages(name,kind,path,is_default,created) VALUES('Ziel','local',?,0,?)`, dir, now())
	target, _ := res.LastInsertId()

	res, _ = s.db.Exec(`INSERT INTO plans(name,kind,schedule,storage_id,created) VALUES('P','files','',0,?)`, now())
	plan, _ := res.LastInsertId()
	content := bytes.Repeat([]byte("bastion "), 50000)
	addSnapshot(t, s, "snap1", plan, def, content)

	if got := s.planStorage(plan); got != def {
		t.Fatalf("plan with storage 0 must use default, got %d", got)
	}
	// agent with a running backup uses the plan's storage
	s.db.Exec(`UPDATE plans SET storage_id=? WHERE id=?`, target, plan)
	s.setAgentStore("a1", s.planStorage(plan))
	if _, id, _ := s.storeFor(&principal{AgentID: "a1"}); id != target {
		t.Fatalf("storeFor: got %d want %d", id, target)
	}
	// restore token uses the snapshot's storage
	if _, id, _ := s.storeFor(&principal{AgentID: "x", RestoreJob: 1, RestoreSnap: "snap1"}); id != def {
		t.Fatalf("storeFor(restore): got %d want %d", id, def)
	}

	job, err := s.startMove(plan, target, "test")
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 100; i++ {
		var st string
		s.db.QueryRow(`SELECT status FROM jobs WHERE id=?`, job).Scan(&st)
		if st != "running" {
			if st != "success" {
				var msg string
				s.db.QueryRow(`SELECT message FROM jobs WHERE id=?`, job).Scan(&msg)
				t.Fatalf("move %s: %s", st, msg)
			}
			break
		}
		time.Sleep(50 * time.Millisecond)
	}
	if s.snapStorage("snap1") != target {
		t.Fatal("snapshot not switched to target storage")
	}
	// the backup is readable from the new storage
	snap, _ := s.loadSnapshot("snap1")
	dst, _ := s.storeByID(target)
	var got []byte
	repo.ReadTree(repo.NewChunkReader(snap.Volumes[0].Tree, dst.Get), func(n *repo.Node) error {
		if n.Type == repo.TypeFile {
			got, _ = io.ReadAll(repo.NewChunkReader(n.Chunks, dst.Get))
		}
		return nil
	})
	if !bytes.Equal(got, content) {
		t.Fatal("content differs after move")
	}
	if _, err := os.Stat(filepath.Join(dir, "snapshots", "snap1.json")); err != nil {
		t.Fatal("snapshot description missing in target storage")
	}
	// GC of the old storage frees the moved chunks (after the grace period)
	src, _ := s.storeByID(def)
	old := time.Now().Add(-7 * time.Hour)
	src.Walk(func(c repo.ChunkInfo) error { return osChtimes(src, c.ID, old) })
	st, err := s.gcStorage(def)
	if err != nil {
		t.Fatal(err)
	}
	if st.Chunks != 0 || st.Freed == 0 {
		t.Fatalf("old storage not cleaned: %+v", st)
	}
	if st2, _ := s.gcStorage(target); st2.Chunks != 2 {
		t.Fatalf("target must keep 2 chunks, has %d", st2.Chunks)
	}
}

func TestIndexLookupAndSearch(t *testing.T) {
	s := testServer(t)
	addSnapshot(t, s, "snapI", 0, s.defaultStorage(), []byte("x"))
	idx, err := s.buildIndex("snapI")
	if err != nil {
		t.Fatal(err)
	}
	vi := idx.Vols["D:"]
	i, ok := vi.lookup("daten/a.txt")
	if !ok || vi.path(i) != "daten/a.txt" {
		t.Fatal("lookup failed")
	}
	s.trees = newIndexCache() // force loading from disk
	idx2, err := s.loadIndex("snapI")
	if err != nil || len(idx2.Vols["D:"].Nodes) != 3 {
		t.Fatal("index not loaded from cache file", err)
	}
}

func TestMigrationOldDatabase(t *testing.T) {
	dir := t.TempDir()
	db, err := openDB(filepath.Join(dir, "old.db"))
	if err != nil {
		t.Fatal(err)
	}
	// running migrate twice must be harmless
	if err := migrate(db); err != nil {
		t.Fatal(err)
	}
	db.Close()

	// optional: a copy of a real 0.1 database (BASTION_TEST_DB)
	src := os.Getenv("BASTION_TEST_DB")
	if src == "" {
		return
	}
	b, err := os.ReadFile(src)
	if err != nil {
		t.Fatal(err)
	}
	cp := filepath.Join(dir, "copy.db")
	os.WriteFile(cp, b, 0o600)
	db, err = openDB(cp)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	var snaps, plans int
	if err := db.QueryRow(`SELECT COUNT(*) FROM snapshots WHERE storage_id=0`).Scan(&snaps); err != nil {
		t.Fatal(err)
	}
	db.QueryRow(`SELECT COUNT(*) FROM plans WHERE storage_id=0`).Scan(&plans)
	t.Logf("Kopie migriert: %d Backups und %d Pläne ohne Speicherort (werden beim Start dem Standard zugeordnet)", snaps, plans)
}

// A backup goes on in its own storage when the server restarts meanwhile.
func TestStorageSurvivesRestart(t *testing.T) {
	s := testServer(t)
	res, _ := s.db.Exec(`INSERT INTO storages(name,kind,path,created) VALUES(?,?,?,1)`, "NAS", "local", t.TempDir())
	nas, _ := res.LastInsertId()
	s.db.Exec(`INSERT INTO agents(id,hostname,os,secret_hash) VALUES(?,?,?,?)`, "a1", "PC1", "linux", "x")
	res, _ = s.db.Exec(`INSERT INTO plans(name,kind,schedule,storage_id,enabled,keep_last,keep_daily,keep_weekly,keep_monthly,bandwidth_kbps,use_snapshot) VALUES(?,?,?,?,1,0,0,0,0,0,0)`, "P", "files", "0 1 * * *", nas)
	plan, _ := res.LastInsertId()
	id, err := s.enqueue("a1", plan, proto.JobBackup, proto.BackupParams{PlanID: plan, Kind: "files"}, "t")
	if err != nil {
		t.Fatal(err)
	}
	if j, err := s.dispatch("a1"); err != nil || j == nil {
		t.Fatalf("Auftrag nicht ausgegeben: %v %v %+v", j, err, s.queryJobs("WHERE j.id=?", []any{id}, 1))
	}
	s.agentStore = map[string]int64{} // what a restart leaves
	if _, id, err := s.storeFor(&principal{AgentID: "a1"}); err != nil || id != nas {
		t.Errorf("Speicherort %d statt %d (%v)", id, nas, err)
	}
}

// A share that is not mounted must not turn into a new, empty repository.
func TestStorageNotMounted(t *testing.T) {
	s := testServer(t)
	dir := filepath.Join(t.TempDir(), "nas")
	os.Mkdir(dir, 0o700)
	res, _ := s.db.Exec(`INSERT INTO storages(name,kind,path,created) VALUES('NAS','local',?,1)`, dir)
	nas, _ := res.LastInsertId()
	addSnapshot(t, s, "s1", 0, nas, []byte("inhalt"))
	s.closeStores() // the server restarts
	away := dir + ".weg"
	unmount := func() {
		t.Helper()
		if err := os.Rename(dir, away); err != nil {
			t.Fatal(err)
		}
		os.Mkdir(dir, 0o700)
	}
	unmount()
	if _, err := s.storeByID(nas); err == nil {
		t.Error("leerer Einhängepunkt wurde als Speicherort geöffnet")
	}
	if list, _ := os.ReadDir(dir); len(list) != 0 {
		t.Errorf("in den Einhängepunkt geschrieben: %v", list)
	}
	os.Remove(dir)
	os.Rename(away, dir)
	st, err := s.storeByID(nas)
	if err != nil {
		t.Fatalf("wieder eingehängt: %v", err)
	}
	// gone while the server runs
	unmount()
	if _, err := s.storeByID(nas); err == nil {
		t.Error("fehlender Speicherort im Betrieb nicht erkannt")
	}
	if _, err := st.Put([]byte("neu")); err == nil {
		t.Error("in den leeren Einhängepunkt gesichert")
	}
	os.Remove(dir)
	os.Rename(away, dir)
	if _, err := s.storeByID(nas); err != nil {
		t.Errorf("nach der Unterbrechung: %v", err)
	}
	// the server starts even when its standard storage is missing
	s.db.Exec(`UPDATE storages SET is_default=(id=?)`, nas)
	s.closeStores()
	unmount()
	if err := s.initStorages(); err != nil {
		t.Errorf("Start ohne Standard-Speicherort: %v", err)
	}
	// data lost for good: usable again once its backups are deleted
	s.db.Exec(`UPDATE snapshots SET deleted=1 WHERE storage_id=?`, nas)
	st, err = s.storeByID(nas)
	if err != nil {
		t.Fatalf("Neuanfang: %v", err)
	}
	if _, err := st.Put([]byte("neu")); err != nil {
		t.Errorf("Neuanfang: %v", err)
	}
}
