package server

import (
	"bytes"
	"encoding/json"
	"net/http/httptest"
	"strings"
	"testing"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

// An Acronis location is searched by the reading agent; the credentials
// reach it only with the job handed out, never the database rows of jobs.
// Picked archives are imported one by one, all backups of an archive into
// the same machine entry, none twice.
func TestAcronisSource(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen) VALUES('acr','ACRONIS01','windows','amd64',?,?,?)`, sha("x"), now(), now())
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen) VALUES('lin','LINUX01','linux','amd64',?,?,?)`, sha("x"), now(), now())
	admin := &user{Name: "admin", Role: "admin"}
	post := func(body any) *httptest.ResponseRecorder {
		b, _ := json.Marshal(body)
		rec := httptest.NewRecorder()
		s.handleAcronisCreate(rec, httptest.NewRequest("POST", "/api/acronis", bytes.NewReader(b)), admin)
		return rec
	}
	if rec := post(map[string]any{"path": `\\nas\acronis`, "agent_id": "lin"}); rec.Code != 400 {
		t.Fatalf("Linux-Agent angenommen: %d", rec.Code)
	}
	if rec := post(map[string]any{"path": `acronis`, "agent_id": "acr"}); rec.Code != 400 {
		t.Fatalf("relativer Pfad angenommen: %d", rec.Code)
	}
	rec := post(map[string]any{"name": "NAS", "path": `\\nas\acronis\`, "agent_id": "acr", "username": `NAS\backup`, "password": "geheim1", "archive_password": "geheim2"})
	if rec.Code != 200 {
		t.Fatalf("Quelle: %d %s", rec.Code, rec.Body)
	}
	var created struct {
		ID    int64 `json:"id"`
		JobID int64 `json:"job_id"`
	}
	json.Unmarshal(rec.Body.Bytes(), &created)
	if created.JobID == 0 {
		t.Fatalf("keine Suche gestartet: %s", rec.Body)
	}
	var stored string
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, created.JobID).Scan(&stored)
	if strings.Contains(stored, "geheim") || !strings.Contains(stored, `\\\\nas\\acronis"`) {
		t.Fatalf("gespeicherter Auftrag: %s", stored)
	}
	var secret []byte
	s.db.QueryRow(`SELECT secret FROM acronis_sources WHERE id=?`, created.ID).Scan(&secret)
	if bytes.Contains(secret, []byte("geheim")) || len(secret) == 0 {
		t.Fatal("Passwort nicht verschlüsselt gespeichert")
	}

	// handed out: with the credentials
	job, err := s.dispatch("acr")
	if err != nil || job == nil || job.Type != proto.JobAcronisScan {
		t.Fatalf("%v %+v", err, job)
	}
	var sp proto.AcronisScanParams
	json.Unmarshal(job.Params, &sp)
	if sp.ShareUser != `NAS\backup` || sp.SharePassword != "geheim1" || sp.ArchivePassword != "geheim2" || sp.Path != `\\nas\acronis` {
		t.Fatalf("ausgelieferter Auftrag: %s", job.Params)
	}
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, created.JobID).Scan(&stored)
	if strings.Contains(stored, "geheim") {
		t.Fatalf("Passwort nach der Auslieferung gespeichert: %s", stored)
	}
	// a second search waits for the first
	if _, err := s.scanAcronisSource(created.ID, "admin"); err == nil {
		t.Fatal("zweite Suche gleichzeitig")
	}

	// the catalog comes back with the result
	cat := proto.AcronisCatalog{Path: `\\nas\acronis`, Archives: []proto.AcronisArchive{{Path: `\\nas\acronis\PC1\Plan\PC1.tibx`, Folder: `PC1\Plan`, Name: "PC1",
		Backups: []proto.AcronisBackup{{ID: "B1", Time: 100}, {ID: "B2", Time: 200}}}}}
	body := jsonStr(proto.JobResult{Success: true, Message: "1 Archiv", Catalog: &cat})
	do(s, "POST", "/api/agent/jobs/"+itoa(created.JobID)+"/result", body, map[string]string{"Authorization": "Bearer agent:acr:x"})
	lr := httptest.NewRecorder()
	s.handleAcronisSources(lr, httptest.NewRequest("GET", "/api/acronis", nil), admin)
	if !strings.Contains(lr.Body.String(), `PC1\\Plan\\PC1.tibx`) || strings.Contains(lr.Body.String(), "geheim") {
		t.Fatalf("Liste: %s", lr.Body)
	}

	// import of picked backups: outside of the source refused
	if rec := importReq(s, map[string]any{"source_id": created.ID, "archive": `\\anderer\x\PC1.tibx`, "backup_id": "B1"}); rec.Code != 400 {
		t.Fatalf("fremder Pfad: %d", rec.Code)
	}
	var first, second struct {
		JobID  int64  `json:"job_id"`
		Target string `json:"target"`
	}
	rec = importReq(s, map[string]any{"source_id": created.ID, "archive": `\\nas\acronis\PC1\Plan\PC1.tibx`, "backup_id": "B1"})
	json.Unmarshal(rec.Body.Bytes(), &first)
	rec2 := importReq(s, map[string]any{"source_id": created.ID, "archive": `\\NAS\acronis\PC1\Plan\PC1.tibx`, "backup_id": "B2"})
	json.Unmarshal(rec2.Body.Bytes(), &second)
	if rec.Code != 200 || rec2.Code != 200 || first.Target == "" || first.Target != second.Target {
		t.Fatalf("Import: %d %s / %d %s", rec.Code, rec.Body, rec2.Code, rec2.Body)
	}
	if rec := importReq(s, map[string]any{"source_id": created.ID, "archive": `\\nas\acronis\PC1\Plan\PC1.tibx`, "backup_id": "B1"}); rec.Code != 409 {
		t.Fatalf("doppelter Import: %d", rec.Code)
	}
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, first.JobID).Scan(&stored)
	var ip proto.ImportParams
	json.Unmarshal([]byte(stored), &ip)
	if strings.Contains(stored, "geheim") || ip.BackupID != "B1" || ip.SourceID != created.ID || ip.Time != 0 {
		t.Fatalf("Importauftrag: %s", stored)
	}
	// the scan job is done; the import is handed out with the credentials
	job, _ = s.dispatch("acr")
	json.Unmarshal(job.Params, &ip)
	if job.Type != proto.JobImport || ip.SharePassword != "geheim1" || ip.ArchivePassword != "geheim2" || ip.BackupID != "B1" {
		t.Fatalf("ausgelieferter Import: %s", job.Params)
	}
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, job.ID).Scan(&stored)
	if strings.Contains(stored, "geheim") || !strings.Contains(stored, `"backup_id":"B1"`) {
		t.Fatalf("laufender Import gespeichert mit: %s", stored)
	}
}

// An archive Acronis moved to another folder is a new path: its backups
// still go to the machine imported before under the same name.
func TestAcronisMovedArchiveMerges(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen) VALUES('acr','ACRONIS01','windows','amd64',?,?,?)`, sha("x"), now(), now())
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,imported) VALUES('old','PC1','windows','amd64','x',1,1)`)
	s.db.Exec(`INSERT INTO snapshots(id,agent_id,plan_id,time,kind,data) VALUES('s-old','old',0,1,'image','{}')`)
	rec := importReq(s, map[string]any{"agent_id": "acr", "archive": `\\nas\neu\PC1.tibx`})
	var res struct {
		JobID  int64  `json:"job_id"`
		Target string `json:"target"`
	}
	json.Unmarshal(rec.Body.Bytes(), &res)
	if res.Target == "old" || res.Target == "" {
		t.Fatalf("%s", rec.Body)
	}
	s.db.Exec(`UPDATE jobs SET status='running',started=? WHERE id=?`, now(), res.JobID)
	var params string
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, res.JobID).Scan(&params)
	snap := repo.Snapshot{Hostname: "pc1"}
	s.importedSnapshot(&snap, params)
	var left int
	s.db.QueryRow(`SELECT COUNT(*) FROM agents WHERE id=?`, res.Target).Scan(&left)
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, res.JobID).Scan(&params)
	if snap.AgentID != "old" || left != 0 || !strings.Contains(params, `"target_agent":"old"`) {
		t.Fatalf("Ziel %s, Platzhalter übrig %d, %s", snap.AgentID, left, params)
	}
	// a further backup of the moved archive goes there right away
	if got := s.acronisImportTarget(`\\NAS\neu\PC1.tibx`); got != "old" {
		t.Fatalf("Folgeimport nach %q", got)
	}
}
