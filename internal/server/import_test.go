package server

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"bastion/internal/hyperv"
	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

func importReq(s *Server, body any) *httptest.ResponseRecorder {
	b, _ := json.Marshal(body)
	rec := httptest.NewRecorder()
	s.handleImport(rec, httptest.NewRequest("POST", "/api/import", bytes.NewReader(b)), &user{Name: "admin", Role: "admin"})
	return rec
}

// An Acronis backup converted to VHDX becomes an image backup of a new
// placeholder entry, with the time of the original backup; the placeholder
// takes part in nothing that needs an agent.
func TestImportImage(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen) VALUES('imp','HV01','windows','amd64',?,?,?)`, sha("x"), now(), now())
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen) VALUES('lin','NAS','linux','amd64',?,?,?)`, sha("y"), now(), now())

	if rec := importReq(s, map[string]any{"agent_id": "imp", "files": []string{`D:\acronis\pc1.tibx`}}); rec.Code != 400 {
		t.Fatalf("tibx direkt: %d", rec.Code)
	}
	if rec := importReq(s, map[string]any{"agent_id": "lin", "files": []string{`/x/pc1.vhdx`}}); rec.Code != 400 {
		t.Fatalf("Linux-Agent: %d", rec.Code)
	}
	orig := time.Date(2026, 11, 30, 22, 15, 0, 0, time.UTC).Unix()
	rec := importReq(s, map[string]any{"agent_id": "imp", "files": []string{` "D:\acronis\PC1 Disk 1.vhdx" `}, "time": orig})
	if rec.Code != 200 {
		t.Fatalf("Import: %d %s", rec.Code, rec.Body)
	}
	var res struct {
		JobID  int64  `json:"job_id"`
		Target string `json:"target"`
	}
	json.Unmarshal(rec.Body.Bytes(), &res)
	var params string
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=? AND agent_id='imp' AND type=?`, res.JobID, proto.JobImport).Scan(&params)
	var ip proto.ImportParams
	json.Unmarshal([]byte(params), &ip)
	if ip.TargetAgent != res.Target || len(ip.Files) != 1 || ip.Files[0] != `D:\acronis\PC1 Disk 1.vhdx` || ip.Time != orig {
		t.Fatalf("Auftrag: %s", params)
	}

	// the agent posts what it read; owner, time and origin come from the job
	s.db.Exec(`UPDATE jobs SET status='running',started=? WHERE id=?`, now(), res.JobID)
	st, _ := s.storeByID(0)
	var tree bytes.Buffer
	tw := repo.NewTreeWriter(&tree)
	tw.Write(&repo.Node{Path: "", Type: repo.TypeDir})
	tw.Flush()
	tid, _ := st.Put(tree.Bytes())
	snap := repo.Snapshot{ID: "20261215T200000-abcdef", AgentID: "imp", Hostname: "PC1", OSVersion: "Windows 11 Pro 24H2 (26100)",
		Kind: "files", PlanID: 5, Time: time.Now(), Volumes: []repo.Volume{{Key: "C:", Tree: []repo.ID{tid}}}}
	if code := postSnapshot(s, "imp", snap); code != http.StatusNoContent {
		t.Fatalf("Snapshot: %d", code)
	}
	var owner, kind, data string
	var ts, plan int64
	s.db.QueryRow(`SELECT agent_id,kind,time,plan_id,data FROM snapshots WHERE id=?`, snap.ID).Scan(&owner, &kind, &ts, &plan, &data)
	var stored repo.Snapshot
	json.Unmarshal([]byte(data), &stored)
	if owner != res.Target || kind != "image" || ts != orig || plan != 0 || stored.Imported != "Acronis" {
		t.Fatalf("owner=%s kind=%s time=%d plan=%d imported=%q", owner, kind, ts, plan, stored.Imported)
	}
	var host, osv string
	s.db.QueryRow(`SELECT hostname,os_version FROM agents WHERE id=?`, res.Target).Scan(&host, &osv)
	if host != "PC1" || osv == "" {
		t.Fatalf("Platzhalter: %q %q", host, osv)
	}
	do(s, "POST", "/api/agent/jobs/"+itoa(res.JobID)+"/result", `{"success":true,"message":"ok"}`, map[string]string{"Authorization": "Bearer agent:imp:x"})
	var jobSnap string
	s.db.QueryRow(`SELECT snapshot_id FROM jobs WHERE id=?`, res.JobID).Scan(&jobSnap)
	if jobSnap != snap.ID {
		t.Fatalf("Auftrag ohne Backup: %q", jobSnap)
	}

	// no updates, plans or reminders for the placeholder
	if n := s.queueAgentUpdates("", "test"); n > 1 {
		t.Fatalf("%d Updates", n)
	}
	var upd int
	s.db.QueryRow(`SELECT COUNT(*) FROM jobs WHERE agent_id=? AND type='update'`, res.Target).Scan(&upd)
	if upd != 0 {
		t.Fatal("Update für den Platzhalter")
	}
	// a normal backup can not claim to be imported
	s.db.Exec(`INSERT INTO jobs(agent_id,plan_id,type,params,status,created,started) VALUES('imp',1,'backup','{}','running',?,?)`, now(), now())
	snap.ID, snap.Imported = "20261215T210000-abcdef", "Acronis"
	postSnapshot(s, "imp", snap)
	s.db.QueryRow(`SELECT data FROM snapshots WHERE id=?`, snap.ID).Scan(&data)
	stored = repo.Snapshot{}
	json.Unmarshal([]byte(data), &stored)
	if stored.Imported != "" || stored.AgentID != "imp" {
		t.Fatalf("Backup als Import ausgegeben: %+v", stored)
	}

	// the agent installed later on that machine is offered the backups
	if prev := s.previousAgent("pc1", []string{"aa:bb:cc:dd:ee:ff"}); prev != res.Target {
		t.Fatalf("Vorgänger: %q", prev)
	}
}

// An Acronis archive on a share: the time comes from the archive, the
// passwords are never shown and are gone once the job ended.
func TestImportAcronisArchive(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen) VALUES('acr','ACRONIS01','windows','amd64',?,?,?)`, sha("x"), now(), now())
	if rec := importReq(s, map[string]any{"agent_id": "acr", "archive": `\\nas\backup\PC1.zip`}); rec.Code != 400 {
		t.Fatalf("keine tibx: %d", rec.Code)
	}
	rec := importReq(s, map[string]any{"agent_id": "acr", "archive": `\\nas\backup\PC1\PC1.tibx`, "share_user": `NAS\backup`,
		"share_password": "geheim1", "archive_password": "geheim2"})
	if rec.Code != 200 {
		t.Fatalf("Import: %d %s", rec.Code, rec.Body)
	}
	var res struct {
		JobID  int64  `json:"job_id"`
		Target string `json:"target"`
	}
	json.Unmarshal(rec.Body.Bytes(), &res)
	var params string
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, res.JobID).Scan(&params)
	var ip proto.ImportParams
	json.Unmarshal([]byte(params), &ip)
	if ip.Archive != `\\nas\backup\PC1\PC1.tibx` || ip.SharePassword != "geheim1" || ip.ArchivePassword != "geheim2" || ip.Time != 0 {
		t.Fatalf("Auftrag: %s", params)
	}
	// the job view never shows them
	jr := httptest.NewRecorder()
	req := httptest.NewRequest("GET", "/api/jobs/"+itoa(res.JobID), nil)
	req.SetPathValue("id", itoa(res.JobID))
	s.handleJob(jr, req, &user{Name: "admin", Role: "admin"})
	if bytes.Contains(jr.Body.Bytes(), []byte("geheim")) {
		t.Fatalf("Passwort in der Auftragsansicht: %s", jr.Body)
	}

	// the agent reports the time of the Acronis backup
	s.db.Exec(`UPDATE jobs SET status='running',started=? WHERE id=?`, now(), res.JobID)
	st, _ := s.storeByID(0)
	var tree bytes.Buffer
	tw := repo.NewTreeWriter(&tree)
	tw.Write(&repo.Node{Path: "", Type: repo.TypeDir})
	tw.Flush()
	tid, _ := st.Put(tree.Bytes())
	when := time.Date(2026, 12, 15, 20, 47, 20, 0, time.UTC)
	snap := repo.Snapshot{ID: "20261215T220000-abcdef", Hostname: "PC1", Time: when, Volumes: []repo.Volume{{Key: "C:", Tree: []repo.ID{tid}}}}
	if code := postSnapshot(s, "acr", snap); code != http.StatusNoContent {
		t.Fatalf("Snapshot: %d", code)
	}
	var ts int64
	s.db.QueryRow(`SELECT time FROM snapshots WHERE id=?`, snap.ID).Scan(&ts)
	if ts != when.Unix() {
		t.Fatalf("Zeit %d, erwartet %d", ts, when.Unix())
	}
	do(s, "POST", "/api/agent/jobs/"+itoa(res.JobID)+"/result", `{"success":true,"message":"ok"}`, map[string]string{"Authorization": "Bearer agent:acr:x"})
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, res.JobID).Scan(&params)
	if bytes.Contains([]byte(params), []byte("geheim")) || !bytes.Contains([]byte(params), []byte("PC1.tibx")) {
		t.Fatalf("nach Ende: %s", params)
	}
}

// An import can go on as a new VM: the choice is checked before the import
// starts, and the VM restore is queued once the backup is stored.
func TestImportThenVM(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen) VALUES('imp','HV01','windows','amd64',?,?,?)`, sha("x"), now(), now())
	target := hyperv.TargetInfo{Kind: "proxmox", ImageVM: true, Bridges: []string{"vmbr0"}, Storages: []hyperv.Storage{{Name: "local-lvm", Type: "lvmthin"}}}
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen,vm_target) VALUES('pve','PVE1','linux','amd64',?,?,?,?)`, sha("y"), now(), now(), jsonStr(target))

	vm := map[string]any{"agent_id": "pve", "name": "PC1-vm", "recovery_switch": "vmbr0", "cpus": 2, "memory_mib": 4096, "storage": "local-lvm", "start": true}
	body := func(vm map[string]any) map[string]any {
		return map[string]any{"agent_id": "imp", "files": []string{`D:\acronis\pc1.vhdx`}, "then_vm": vm}
	}
	if rec := importReq(s, body(map[string]any{"agent_id": "imp", "name": "x"})); rec.Code != 400 {
		t.Fatalf("kein VM-Host: %d", rec.Code)
	}
	if rec := importReq(s, body(map[string]any{"agent_id": "pve", "name": "x", "recovery_switch": "vmbr0", "cpus": 2, "memory_mib": 4096})); rec.Code != 400 {
		t.Fatalf("ohne Proxmox-Speicher: %d", rec.Code)
	}
	rec := importReq(s, body(vm))
	if rec.Code != 200 {
		t.Fatalf("Import: %d %s", rec.Code, rec.Body)
	}
	var res struct {
		JobID int64 `json:"job_id"`
	}
	json.Unmarshal(rec.Body.Bytes(), &res)

	s.db.Exec(`UPDATE jobs SET status='running',started=? WHERE id=?`, now(), res.JobID)
	st, _ := s.storeByID(0)
	var tree bytes.Buffer
	tw := repo.NewTreeWriter(&tree)
	tw.Write(&repo.Node{Path: "", Type: repo.TypeDir})
	tw.Flush()
	tid, _ := st.Put(tree.Bytes())
	snap := repo.Snapshot{ID: "20261215T200000-abcdef", AgentID: "imp", Hostname: "PC1", OS: "windows", Kind: "image", Time: time.Now(),
		Volumes: []repo.Volume{{Key: "C:", Tree: []repo.ID{tid}}}, Layout: &layout.Machine{Firmware: "bios", Disks: []layout.Disk{
			{Style: "mbr", Size: 64 << 30, System: true, Partitions: []layout.Partition{{Role: layout.RoleSystem, Volume: "C:", Size: 63 << 30}}}}}}
	if code := postSnapshot(s, "imp", snap); code != http.StatusNoContent {
		t.Fatalf("Snapshot: %d", code)
	}
	do(s, "POST", "/api/agent/jobs/"+itoa(res.JobID)+"/result", `{"success":true,"message":"ok"}`, map[string]string{"Authorization": "Bearer agent:imp:x"})

	var vmJob int64
	var params, log string
	s.db.QueryRow(`SELECT COALESCE(json_extract(params,'$.vm_job'),0),log FROM jobs WHERE id=?`, res.JobID).Scan(&vmJob, &log)
	if vmJob == 0 {
		t.Fatalf("keine VM angelegt: %s", log)
	}
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=? AND agent_id='pve' AND type=?`, vmJob, proto.JobRestoreVM).Scan(&params)
	var rp proto.RestoreVMParams
	json.Unmarshal([]byte(params), &rp)
	if rp.SnapshotID != snap.ID || rp.Name != "PC1-vm" || rp.Storage != "local-lvm" || rp.RecoverySwitch != "vmbr0" || !rp.Start {
		t.Fatalf("VM-Auftrag: %s", params)
	}
}
