package server

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

// poll sends one agent poll; it returns at once with a job or after a short
// wait (the server would wait 25 s for jobs). Without a job the answer is
// empty (the request ends before the server answers).
func poll(t *testing.T, s *Server, auth string, info proto.AgentInfo) (int, proto.Job) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 300*time.Millisecond)
	defer cancel()
	r := httptest.NewRequest("POST", "/api/agent/poll", strings.NewReader(jsonStr(info))).WithContext(ctx)
	r.Header.Set("Authorization", "Bearer "+auth)
	r.RemoteAddr = "10.9.9.9:1000"
	w := httptest.NewRecorder()
	s.Handler().ServeHTTP(w, r)
	var j proto.Job
	json.Unmarshal(w.Body.Bytes(), &j)
	return w.Code, j
}

var (
	optiplex  = &proto.Hardware{Manufacturer: "Dell Inc.", Model: "OptiPlex 3070", Serial: "30ZGG53", UUID: "4C4C4544-0030-5A10-8047-B3C04F473533"}
	precision = &proto.Hardware{Manufacturer: "Dell Inc.", Model: "Precision Tower 3420", Serial: "7XK1234", UUID: "4C4C4544-0058-4B10-8031-B7C04F313233"}
)

func agentInfo(machine string, hw *proto.Hardware, macs ...string) proto.AgentInfo {
	return proto.AgentInfo{Hostname: "DESKTOP-F13APF2", OS: "windows", Arch: "amd64", Version: "9.9.9", MachineID: machine, Hardware: hw, MACs: macs, IPs: []string{"192.168.1.120"}}
}

// A restored image on other hardware polls with the identity of the original
// while the original still runs: it becomes an agent of its own and gets
// none of the original's jobs; the restore record gets its hardware.
func TestCloneSplit(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled) VALUES('orig','DESKTOP-F13APF2','windows','amd64',?,?)`, sha("geheim"), now())
	auth := "agent:orig:geheim"
	if code, j := poll(t, s, auth, agentInfo("aaaa", optiplex, "a4:bb:6d:6a:df:2e")); code >= 300 || j.Type != "" {
		t.Fatalf("Original: %d %+v", code, j)
	}
	var known string
	s.db.QueryRow(`SELECT machine_id FROM agents WHERE id='orig'`).Scan(&known)
	if known != "aaaa" {
		t.Fatalf("Kennung nicht gespeichert: %q", known)
	}
	// an image restore of the original's backup, before restore records existed
	snap := repo.Snapshot{ID: "img", AgentID: "orig", Hostname: "DESKTOP-F13APF2", Kind: "image", OS: "windows", Machine: optiplex}
	s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES('img','orig',?)", jsonStr(snap))
	s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,finished,message) VALUES('orig','restore_image','success','{"snapshot_id":"img"}',?,?,'Image erfolgreich wiederhergestellt')`, now(), now())
	s.enqueue("orig", 0, proto.JobBackup, proto.BackupParams{Kind: "image"}, "test")

	code, j := poll(t, s, auth, agentInfo("bbbb", precision, "18:66:da:00:00:01"))
	var id proto.IdentityParams
	if code != 200 || j.Type != proto.JobIdentity || json.Unmarshal(j.Params, &id) != nil || id.AgentID == "" || id.Secret == "" || id.CloneOf != "orig" {
		t.Fatalf("Klon bekam keine eigene Identität: %d %+v", code, j)
	}
	var cloneOf, machine string
	s.db.QueryRow(`SELECT clone_of,machine_id FROM agents WHERE id=?`, id.AgentID).Scan(&cloneOf, &machine)
	if cloneOf != "orig" || machine != "bbbb" {
		t.Fatalf("Klon-Agent: %q %q", cloneOf, machine)
	}
	// the clone works with its new identity, the backup stays with the original
	if code, j := poll(t, s, "agent:"+id.AgentID+":"+id.Secret, agentInfo("bbbb", precision)); code >= 300 || j.ID != 0 || j.Type != "" {
		t.Fatalf("Klon mit neuer Identität: %d %+v", code, j)
	}
	if code, j := poll(t, s, auth, agentInfo("aaaa", optiplex)); code != 200 || j.Type != proto.JobBackup {
		t.Fatalf("Original bekommt seinen Auftrag nicht: %d %+v", code, j)
	}
	recs := s.restoreRecords("", nil, 5)
	if len(recs) != 1 || recs[0].Report.FirstBoot == nil || !recs[0].Report.FirstBoot.Guessed || recs[0].Report.Hardware.Serial != "7XK1234" ||
		recs[0].Report.FirstBoot.AgentID != id.AgentID || recs[0].SourceInfo.Hardware.Serial != "30ZGG53" {
		t.Fatalf("Protokoll: %+v", recs)
	}
	// the clone could not save its identity and asks again: same agent
	code, j = poll(t, s, auth, agentInfo("bbbb", precision))
	var again proto.IdentityParams
	json.Unmarshal(j.Params, &again)
	if code != 200 || again.AgentID != id.AgentID || again.Secret == id.Secret {
		t.Fatalf("erneute Anfrage: %+v", again)
	}
	if code, _ := poll(t, s, "agent:"+id.AgentID+":"+id.Secret, agentInfo("bbbb", precision)); code != 401 {
		t.Fatalf("altes Geheimnis gilt noch: %d", code)
	}
	var n int
	s.db.QueryRow(`SELECT COUNT(*) FROM agents WHERE clone_of='orig'`).Scan(&n)
	if n != 1 {
		t.Fatalf("%d Klon-Agents", n)
	}
}

// The original is gone (hardware failure) and the restored system runs on
// new hardware: it keeps the identity; the rescue system's note names the job.
func TestHardwareChangeWithRestoreNote(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen,machine_id,hardware) VALUES('orig','PC1','windows','amd64',?,?,?,'aaaa',?)`,
		sha("geheim"), now(), now()-3600, jsonStr(optiplex))
	snap := repo.Snapshot{ID: "img", AgentID: "orig", Hostname: "PC1", Kind: "image", OS: "windows"}
	s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES('img','orig',?)", jsonStr(snap))
	res, _ := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,started,updated) VALUES('orig','restore_image','running','{"snapshot_id":"img"}',?,?,?)`, now(), now(), now())
	job, _ := res.LastInsertId()
	// result of an older rescue system: no hardware
	do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/result", job), `{"success":true,"message":"Image erfolgreich wiederhergestellt"}`, map[string]string{"Authorization": "Bearer agent:orig:geheim"})

	info := agentInfo("bbbb", precision)
	info.Restored = &proto.RestoredMarker{JobID: job, SnapshotID: "img"}
	if code, j := poll(t, s, "agent:orig:geheim", info); code >= 300 || j.Type != "" {
		t.Fatalf("neue Hardware: %d %+v", code, j)
	}
	var machine string
	s.db.QueryRow(`SELECT machine_id FROM agents WHERE id='orig'`).Scan(&machine)
	recs := s.restoreRecords("", nil, 5)
	if machine != "bbbb" || len(recs) != 1 || recs[0].Report.FirstBoot == nil || recs[0].Report.FirstBoot.Guessed || recs[0].Report.Hardware.Model != "Precision Tower 3420" {
		t.Fatalf("%q %+v", machine, recs)
	}
	var audit int
	s.db.QueryRow(`SELECT COUNT(*) FROM audit WHERE action='hardware_changed' AND detail LIKE '%OptiPlex 3070%Precision Tower 3420%'`).Scan(&audit)
	if audit != 1 {
		t.Error("Hardwarewechsel nicht protokolliert")
	}
	// a note naming another machine's job is ignored
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled) VALUES('other','PC2',?,?)`, sha("x"), now())
	info.Restored = &proto.RestoredMarker{JobID: job}
	s.db.Exec(`UPDATE restores SET report='{}' WHERE job_id=?`, job)
	poll(t, s, "agent:other:x", agentInfo("cccc", optiplex))
	poll(t, s, "agent:other:x", info)
	if r := s.restoreRecords("", nil, 5); r[0].Report.FirstBoot != nil {
		t.Error("fremder Hinweis übernommen")
	}
}

// An older agent sends no hardware identity: a second machine with entirely
// different network cards gets no jobs while the original runs.
func TestOldCloneGetsNoJobs(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled) VALUES('orig','PC1','windows','amd64',?,?)`, sha("geheim"), now())
	poll(t, s, "agent:orig:geheim", agentInfo("aaaa", optiplex, "a4:bb:6d:6a:df:2e", "00:15:5d:40:62:a4"))
	s.enqueue("orig", 0, proto.JobBackup, proto.BackupParams{Kind: "image"}, "test")
	old := agentInfo("", nil, "18:66:da:00:00:01")
	old.Version = "0.5.1"
	code, j := poll(t, s, "agent:orig:geheim", old)
	if j.Type == proto.JobBackup || (code != 409 && j.Type != proto.JobUpdate) {
		t.Fatalf("alter Klon: %d %+v", code, j)
	}
	var seen int64
	s.db.QueryRow(`SELECT clone_seen FROM agents WHERE id='orig'`).Scan(&seen)
	if seen == 0 {
		t.Error("Klon nicht vermerkt")
	}
	// the same machine with one network card more is no clone
	same := agentInfo("", nil, "a4:bb:6d:6a:df:2e", "98:de:d0:04:a0:bd")
	if _, j := poll(t, s, "agent:orig:geheim", same); j.Type != proto.JobBackup {
		t.Fatalf("Original ohne Kennung bekommt seinen Auftrag nicht: %+v", j)
	}
}

func TestDisjointMACs(t *testing.T) {
	if !disjointMACs([]string{"a4:bb:6d:6a:df:2e"}, []string{"A4-BB-6D-6A-DF-2F"}) || disjointMACs([]string{"a4:bb:6d:6a:df:2e"}, []string{"A4-BB-6D-6A-DF-2E", "x"}) ||
		disjointMACs(nil, []string{"a4:bb:6d:6a:df:2e"}) {
		t.Error("disjointMACs")
	}
}

// The host starts the restored VM before it reports the job: the first
// polls with the note come while the job still runs; the agent keeps
// sending it, and after the split it comes from the clone's own identity.
func TestFirstBootBeforeJobDone(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled) VALUES('orig','PC1','windows','amd64',?,?)`, sha("geheim"), now())
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled) VALUES('host','hv01','windows','amd64',?,?)`, sha("h"), now())
	poll(t, s, "agent:orig:geheim", agentInfo("aaaa", optiplex))
	snap := repo.Snapshot{ID: "img", AgentID: "orig", Hostname: "PC1", Kind: "image", OS: "windows"}
	s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES('img','orig',?)", jsonStr(snap))
	res, _ := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,started,updated) VALUES('host','restore_vm','running','{"snapshot_id":"img"}',?,?,?)`, now(), now(), now())
	job, _ := res.LastInsertId()
	hyperv := &proto.Hardware{Manufacturer: "Microsoft Corporation", Model: "Virtual Machine", Serial: "1234-5678", Virtual: "Hyper-V"}
	info := agentInfo("vvvv", hyperv)
	info.Restored = &proto.RestoredMarker{JobID: job, SnapshotID: "img"}

	code, j := poll(t, s, "agent:orig:geheim", info)
	var id proto.IdentityParams
	if code != 200 || j.Type != proto.JobIdentity || json.Unmarshal(j.Params, &id) != nil {
		t.Fatalf("Klon: %d %+v", code, j)
	}
	do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/result", job), `{"success":true,"message":"VM erstellt"}`, map[string]string{"Authorization": "Bearer agent:host:h"})
	if r := s.restoreRecords("", nil, 5); len(r) != 1 || r[0].Report.FirstBoot != nil {
		t.Fatalf("vor dem Hinweis: %+v", r)
	}
	poll(t, s, "agent:"+id.AgentID+":"+id.Secret, info)
	r := s.restoreRecords("", nil, 5)
	if len(r) != 1 || r[0].Report.FirstBoot == nil || r[0].Report.FirstBoot.Guessed || r[0].Report.FirstBoot.AgentID != id.AgentID ||
		r[0].Report.FirstBoot.Hardware.Virtual != "Hyper-V" {
		t.Fatalf("erster Start: %+v", r)
	}
	// a clone of another machine can not claim the job
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled,clone_of) VALUES('fremd','PC9',?,?,'other')`, sha("x"), now())
	s.db.Exec(`UPDATE restores SET report='{}'`)
	poll(t, s, "agent:fremd:x", info)
	if r := s.restoreRecords("", nil, 5); r[0].Report.FirstBoot != nil {
		t.Error("fremder Klon übernommen")
	}
}

// The rescue system of an image restore into a new VM gets an identity of
// its own for the agent in the VM: a clone of the original, recorded with
// the restore job; its first start completes the restore record.
func TestGuestIdentity(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen,machine_id) VALUES('orig','PC1','windows','amd64',?,?,?,'aaaa')`, sha("geheim"), now(), now())
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled) VALUES('host','hv01','windows','amd64',?,?)`, sha("h"), now())
	snap := repo.Snapshot{ID: "img", AgentID: "orig", Hostname: "PC1", Kind: "image", OS: "windows"}
	s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES('img','orig',?)", jsonStr(snap))
	newJob := func(typ string) (int64, string) {
		res, _ := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,started,updated) VALUES('host',?,'running','{"snapshot_id":"img","name":"PC1-restore"}',?,?,?)`, typ, now(), now(), now())
		job, _ := res.LastInsertId()
		tok := randToken(16)
		s.db.Exec(`INSERT INTO restore_tokens(hash,job_id,snapshot_id,agent_id,expires) VALUES(?,?,'img','host',?)`, sha(tok), job, now()+3600)
		s.db.Exec(`INSERT INTO vm_guest(job_id) VALUES(?)`, job)
		return job, "Bearer restore:" + tok
	}
	job, auth := newJob(proto.JobRestoreVM)
	ask := func(job int64, auth string) (int, proto.IdentityParams) {
		w := do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/identity", job), `{}`, map[string]string{"Authorization": auth})
		var id proto.IdentityParams
		json.Unmarshal(w.Body.Bytes(), &id)
		return w.Code, id
	}
	code, id := ask(job, auth)
	if code != 200 || id.AgentID == "" || id.Secret == "" || id.CloneOf != "orig" {
		t.Fatalf("%d %+v", code, id)
	}
	// asked again (rescue restarted): same agent, new secret
	if _, again := ask(job, auth); again.AgentID != id.AgentID || again.Secret == id.Secret {
		t.Fatalf("erneut: %+v", again)
	} else {
		id = again
	}
	// other job, other token, the original's own credentials: refused
	if code, _ := ask(job+1, auth); code != 403 {
		t.Errorf("fremder Auftrag: %d", code)
	}
	if code, _ := ask(job, "Bearer agent:orig:geheim"); code != 403 {
		t.Errorf("Agent-Anmeldung: %d", code)
	}
	if bt, btAuth := newJob(proto.JobBootTest); true {
		if code, _ := ask(bt, btAuth); code != 409 {
			t.Errorf("Starttest bekam eine Identität: %d", code)
		}
	}
	var n int
	s.db.QueryRow(`SELECT COUNT(*) FROM agents WHERE clone_of='orig'`).Scan(&n)
	if n != 1 {
		t.Fatalf("%d Klon-Agents", n)
	}
	// the host reports the job, the VM starts with the new identity and the note
	do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/result", job), `{"success":true,"message":"VM erstellt"}`, map[string]string{"Authorization": "Bearer agent:host:h"})
	info := agentInfo("vvvv", &proto.Hardware{Manufacturer: "Microsoft Corporation", Model: "Virtual Machine", Serial: "1", Virtual: "Hyper-V"})
	info.Hostname = "PC1"
	info.Restored = &proto.RestoredMarker{JobID: job}
	if code, j := poll(t, s, "agent:"+id.AgentID+":"+id.Secret, info); code >= 300 || j.Type != "" {
		t.Fatalf("Poll der VM: %d %+v", code, j)
	}
	r := s.restoreRecords("", nil, 5)
	if len(r) != 1 || r[0].Report.FirstBoot == nil || r[0].Report.FirstBoot.AgentID != id.AgentID {
		t.Fatalf("erster Start: %+v", r)
	}
	var machine string
	s.db.QueryRow(`SELECT machine_id FROM agents WHERE id=?`, id.AgentID).Scan(&machine)
	if machine != "vvvv" {
		t.Errorf("Kennung der VM: %q", machine)
	}
}

// A system restored from an older backup brings its older agent back: at
// its first start it gets the current one if agents are updated
// automatically.
func TestFirstBootUpdatesAgent(t *testing.T) {
	s := testServer(t)
	binMu.Lock()
	saved := binaries
	binaries = map[string]agentBinary{"windows-amd64": {OSArch: "windows-amd64", Version: "0.6.0", Path: "agents/windows-amd64/bastion-agent.exe"}}
	binMu.Unlock()
	defer func() { binMu.Lock(); binaries = saved; binMu.Unlock() }()

	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen,machine_id) VALUES('orig','PC1','windows','amd64',?,?,?,'aaaa')`,
		sha("geheim"), now(), now()-3600)
	snap := repo.Snapshot{ID: "img", AgentID: "orig", Hostname: "PC1", Kind: "image", OS: "windows"}
	s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES('img','orig',?)", jsonStr(snap))
	res, _ := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,started,updated) VALUES('orig','restore_image','running','{"snapshot_id":"img"}',?,?,?)`, now(), now(), now())
	job, _ := res.LastInsertId()
	do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/result", job), `{"success":true,"message":"ok"}`, map[string]string{"Authorization": "Bearer agent:orig:geheim"})

	info := agentInfo("bbbb", precision)
	info.Version = "0.5.0"
	info.Restored = &proto.RestoredMarker{JobID: job, SnapshotID: "img"}
	updates := func() (n int) {
		s.db.QueryRow(`SELECT COUNT(*) FROM jobs WHERE agent_id='orig' AND type=? AND created_by='Erster Start'`, proto.JobUpdate).Scan(&n)
		return
	}
	poll(t, s, "agent:orig:geheim", info)
	if n := updates(); n != 0 {
		t.Fatalf("Update ohne automatische Aktualisierung: %d", n)
	}

	s.setSetting("auto_update_agents", "1")
	s.db.Exec(`UPDATE restores SET report=json_remove(report,'$.first_boot') WHERE job_id=?`, job)
	poll(t, s, "agent:orig:geheim", info)
	poll(t, s, "agent:orig:geheim", info) // the note comes with every poll
	if n := updates(); n != 1 {
		t.Fatalf("Updates beim ersten Start: %d, erwartet 1", n)
	}
}
