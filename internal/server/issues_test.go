package server

import (
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"bastion/internal/hyperv"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

// A restore token reads data only while its job is wanted, and a code gives
// out one valid token at a time.
func TestRestoreTokenLifetime(t *testing.T) {
	s := testServer(t)
	addSnapshot(t, s, "snap", 0, 0, []byte("inhalt"))
	s.db.Exec(`INSERT INTO agents(id,hostname) VALUES('a','PC')`)
	id, _ := s.enqueue("a", 0, proto.JobRestoreImage, map[string]string{"snapshot_id": "snap"}, "t")
	s.db.Exec(`UPDATE jobs SET status='waiting' WHERE id=?`, id)
	tok, code := s.newRestoreToken(id, "snap", "a", true)
	redeem := func() (string, int) {
		s.codes.sweep()
		w := do(s, "POST", "/api/rescue/code", `{"code":"`+code+`"}`, nil)
		_, rest, _ := strings.Cut(w.Body.String(), `"token":"`)
		tok, _, _ := strings.Cut(rest, `"`)
		return tok, w.Code
	}
	info := func(tok string) int {
		return do(s, "GET", "/api/rescue/info", "", map[string]string{"Authorization": "Bearer restore:" + tok}).Code
	}
	if info(tok) != 200 {
		t.Fatal("Token gilt nicht")
	}
	first, c := redeem()
	if c != 200 || info(first) != 200 {
		t.Fatalf("Code nicht eingelöst: %d", c)
	}
	second, _ := redeem()
	if info(second) != 200 || info(first) == 200 {
		t.Error("nach erneutem Einlösen muss nur das letzte Token gelten")
	}
	s.db.Exec(`UPDATE jobs SET status='running',cancel=1 WHERE id=?`, id)
	if info(second) == 200 {
		t.Error("Token liest nach dem Abbruch weiter")
	}
	auth := map[string]string{"Authorization": "Bearer restore:" + second}
	if w := do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/progress", id), `{"percent":1}`, auth); w.Code != 200 || !strings.Contains(w.Body.String(), `"cancel":true`) {
		t.Errorf("Rettungssystem erfährt nichts vom Abbruch: %d %s", w.Code, w.Body)
	}
	if _, c := redeem(); c == 200 {
		t.Error("Code nach dem Abbruch eingelöst")
	}
}

// An agent reads only chunks of the backup a running job of its own needs,
// and asks for missing ones only during a backup.
func TestChunkAccess(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash) VALUES('a','PC',?)`, sha("x"))
	auth := map[string]string{"Authorization": "Bearer agent:a:x"}
	for _, n := range []string{"eins", "zwei"} {
		addSnapshot(t, s, n, 0, 0, []byte("inhalt "+n))
	}
	st, _ := s.storeByID(s.snapStorage("eins"))
	get := func(content string) int {
		id, _ := st.Put([]byte(content)) // stored already, only for its hash
		return do(s, "GET", "/api/agent/chunks/"+id.String(), "", auth).Code
	}
	missing := func() int { return do(s, "POST", "/api/agent/chunks/missing", `{"ids":[]}`, auth).Code }
	if get("inhalt eins") != 403 || missing() != 409 {
		t.Fatal("Zugriff ohne laufenden Auftrag")
	}
	id, _ := s.enqueue("a", 0, proto.JobRestoreFiles, proto.RestoreFilesParams{SnapshotID: "eins"}, "t")
	s.db.Exec(`UPDATE jobs SET status='running' WHERE id=?`, id)
	if c := get("inhalt eins"); c != 200 {
		t.Errorf("eigener Block: %d", c)
	}
	if get("inhalt zwei") != 403 {
		t.Error("Block eines anderen Backups gelesen")
	}
	if missing() != 409 {
		t.Error("Blocksuche während einer Wiederherstellung")
	}
	s.db.Exec(`UPDATE jobs SET type='backup',params=? WHERE id=?`, jsonStr(proto.BackupParams{Parent: "zwei"}), id)
	sn, _ := s.loadSnapshot("zwei")
	list := do(s, "GET", "/api/agent/chunks/"+sn.Volumes[0].Tree[0].String(), "", auth).Code
	if list != 200 || get("inhalt zwei") != 403 || get("inhalt eins") != 403 || missing() != 200 {
		t.Error("Backup: nur die Dateiliste des vorigen Backups darf gelesen werden")
	}
}

// Failed logins slow an account down but never lock it.
func TestLoginDelay(t *testing.T) {
	s := testServer(t)
	if s.loginDelay("chef") != 0 {
		t.Fatal("Verzögerung ohne Fehlversuch")
	}
	for range 100 {
		s.login.fail("user:chef")
	}
	if d := s.loginDelay("Chef"); d != maxLoginDelay {
		t.Errorf("Verzögerung %v", d)
	}
	if d := s.loginDelay("andere"); d != 0 {
		t.Errorf("fremdes Konto verzögert: %v", d)
	}
	// wrong monitor tokens do not count against logins from that address
	for range 20 {
		s.login.fail("monitor:10.1.1.1")
	}
	r := httptest.NewRequest("POST", "/api/login", nil)
	r.RemoteAddr = "10.1.1.1:5"
	if s.loginBlocked(r, "andere") {
		t.Error("Monitor-Fehlversuche sperren die Anmeldung")
	}
}

func TestClientIPProxy(t *testing.T) {
	for _, c := range []struct{ remote, header, want string }{
		{"127.0.0.1:9", "1.2.3.4, 10.0.0.7", "10.0.0.7"}, // only what the proxy itself added counts
		{"127.0.0.1:9", "", "127.0.0.1"},
		{"10.0.0.9:9", "1.2.3.4", "10.0.0.9"},
	} {
		r := httptest.NewRequest("GET", "http://x/", nil)
		r.RemoteAddr = c.remote
		if c.header != "" {
			r.Header.Set("X-Forwarded-For", c.header)
		}
		if got := clientIP(r); got != c.want {
			t.Errorf("%+v: %s", c, got)
		}
	}
}

// One agent can neither fill the agent list nor the VM list without end.
func TestIdentityLimits(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,machine_id,last_seen,enrolled) VALUES('orig','PC','windows','amd64',?,'m0',?,?)`, sha("x"), now(), now())
	for i := range maxClonesPerDay {
		s.db.Exec(`INSERT INTO agents(id,hostname,clone_of,enrolled) VALUES(?,'PC','orig',?)`, fmt.Sprint("c", i), now())
	}
	w, info := httptest.NewRecorder(), agentInfo("neu", optiplex)
	if _, ok := s.splitClone(w, "orig", "PC", &info); ok || w.Code != 429 {
		t.Errorf("weiterer Klon angenommen: %d", w.Code)
	}

	list := func(prefix string, n int) (vms []hyperv.VM) {
		for i := range n {
			vms = append(vms, hyperv.VM{ID: fmt.Sprint(prefix, i), Name: "vm"})
		}
		return vms
	}
	count := func() (n int) {
		s.db.QueryRow(`SELECT COUNT(*) FROM vms WHERE agent_id='orig'`).Scan(&n)
		return n
	}
	s.saveVMs("orig", list("a", maxVMs+10))
	if n := count(); n != maxVMs {
		t.Errorf("%d VMs gespeichert", n)
	}
	for _, p := range []string{"b", "c", "d"} {
		s.saveVMs("orig", list(p, maxVMs))
	}
	if n := count(); n > maxVMRows {
		t.Errorf("%d VM-Zeilen", n)
	}
	s.saveVMs("orig", list("e", 1))
	s.db.Exec(`UPDATE vms SET gone=? WHERE gone>0`, now()-forgetVMs-1)
	s.pruneVMs()
	if n := count(); n != 1 {
		t.Errorf("nach dem Aufräumen %d VMs", n)
	}
}

// Two requests at the same moment store one backup for the job.
func TestSnapshotOncePerJob(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname) VALUES('a','PC')`)
	id, _ := s.enqueue("a", 0, proto.JobBackup, proto.BackupParams{Kind: "files"}, "t")
	s.db.Exec(`UPDATE jobs SET status='running' WHERE id=?`, id)
	codes := make(chan int, 8)
	for i := range cap(codes) {
		go func() {
			codes <- postSnapshot(s, "a", repo.Snapshot{ID: fmt.Sprintf("%032d", i), Kind: "files", Time: time.Now()})
		}()
	}
	ok := 0
	for range cap(codes) {
		if c := <-codes; c < 300 {
			ok++
		}
	}
	var n int
	s.db.QueryRow(`SELECT COUNT(*) FROM snapshots WHERE agent_id='a'`).Scan(&n)
	if ok != 1 || n != 1 {
		t.Errorf("%d angenommen, %d gespeichert", ok, n)
	}
}

func TestRescueTime(t *testing.T) {
	var st proto.ServerTime
	w := do(testServer(t), "GET", "/api/rescue/time", "", nil)
	if json.Unmarshal(w.Body.Bytes(), &st) != nil || w.Code != 200 || len(st.Zones) == 0 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	_, off := time.Now().Zone()
	if d := time.Now().Unix() - st.Now; d < 0 || d > 5 || st.Zones[0].Offset != off {
		t.Errorf("falsche Zeit: %+v", st)
	}
}
