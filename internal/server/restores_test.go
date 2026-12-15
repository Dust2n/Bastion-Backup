package server

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"
	"time"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

// A successful restore leaves a record with the backup, the software and
// the hardware; failed restores and backups leave none.
func TestRestoreRecord(t *testing.T) {
	s := testServer(t)
	addUser(s, "restoreadmin", "ein-langes-passwort")
	tok, _ := rescueLogin(t, s, "restoreadmin", "ein-langes-passwort")
	admin := map[string]string{"Authorization": "Bearer session:" + tok, "X-Bastion": "1"}
	agent := map[string]string{"Authorization": "Bearer agent:a1:geheim"}
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled,os_version) VALUES('a1','PC-ZIEL',?,?,'Windows 11 Pro 24H2 (26100)')`, sha("geheim"), now())
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled,os_version) VALUES('src','PC-QUELLE',?,?,'Windows 10 Pro 22H2 (19045)')`, sha("x"), now())
	taken := time.Date(2026, 12, 1, 22, 0, 0, 0, time.UTC)
	snap := repo.Snapshot{ID: "s1", AgentID: "src", Hostname: "PC-QUELLE", Kind: "files", OS: "windows", Time: taken, Volumes: []repo.Volume{{Key: "D:"}}}
	s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES('s1','src',?)", jsonStr(snap))
	job := func(typ string) int64 {
		res, _ := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,started,updated,created_by) VALUES('a1',?,'running',?,?,?,?,'restoreadmin')`,
			typ, `{"snapshot_id":"s1","volume":"D:"}`, now(), now(), now())
		id, _ := res.LastInsertId()
		return id
	}
	report := proto.RestoreReport{Software: "Bastion-Agent 9.9.9", Environment: "Windows 11 Pro 24H2 (26100)", Target: `E:\Rueck`,
		Items: []string{"D: Projekte"}, Files: 12, Bytes: 3 << 20, Hardware: &proto.Hardware{Manufacturer: "LENOVO", Model: "ThinkPad T14",
			Serial: "PF2X4K1", Firmware: "uefi", CPU: "AMD Ryzen 7", Threads: 16, Memory: 32 << 30}}

	failed := job(proto.JobRestoreFiles)
	do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/result", failed), jsonStr(proto.JobResult{Message: "Zugriff verweigert", Report: &report}), agent)
	ok := job(proto.JobRestoreFiles)
	if w := do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/result", ok), jsonStr(proto.JobResult{Success: true, Message: "12 Dateien", Report: &report}), agent); w.Code != 200 {
		t.Fatalf("Ergebnis: %d %s", w.Code, w.Body)
	}

	var recs []restoreRecord
	w := do(s, "GET", "/api/restores", "", admin)
	if json.Unmarshal(w.Body.Bytes(), &recs) != nil || len(recs) != 1 {
		t.Fatalf("Protokoll: %d %s", w.Code, w.Body)
	}
	r := recs[0]
	if r.JobID != ok || r.Source != "PC-QUELLE" || r.SourceOS != "Windows 10 Pro 22H2 (19045)" || r.TargetHost != "PC-ZIEL" ||
		r.User != "restoreadmin" || r.SnapshotTime != taken.Unix() || r.Report == nil || r.Report.Hardware.Serial != "PF2X4K1" || r.Report.Software != "Bastion-Agent 9.9.9" {
		t.Fatalf("Eintrag unvollständig: %+v %+v", r, r.Report)
	}
	// the record outlives the backup
	s.db.Exec("UPDATE snapshots SET deleted=1 WHERE id='s1'")
	var j jobRow
	if json.Unmarshal(do(s, "GET", fmt.Sprintf("/api/jobs/%d", ok), "", admin).Body.Bytes(), &j) != nil || j.Restore == nil || j.Restore.Source != "PC-QUELLE" {
		t.Fatalf("Auftragsdetail ohne Protokoll: %+v", j.Restore)
	}
	csv := do(s, "GET", "/api/restores.csv", "", admin).Body.String()
	for _, want := range []string{"PF2X4K1", "ThinkPad T14", "Bastion-Agent 9.9.9", "PC-QUELLE", "Dateien", `E:\Rueck`} {
		if !strings.Contains(csv, want) {
			t.Errorf("CSV ohne %q:\n%s", want, csv)
		}
	}
	if w := do(s, "GET", "/api/restores?q=ThinkPad", "", admin); !strings.Contains(w.Body.String(), "PF2X4K1") {
		t.Error("Suche nach Hardware findet den Eintrag nicht")
	}
	if w := do(s, "GET", "/api/restores?q=gibtsnicht", "", admin); strings.TrimSpace(w.Body.String()) != "[]" {
		t.Errorf("Suche ohne Treffer: %s", w.Body)
	}
	var audit int
	s.db.QueryRow("SELECT COUNT(*) FROM audit WHERE action='restore_done' AND detail LIKE '%PF2X4K1%'").Scan(&audit)
	if audit != 1 {
		t.Error("kein Audit-Eintrag mit Hardware")
	}
	if do(s, "GET", "/api/restores", "", nil).Code != 401 {
		t.Error("Protokoll ohne Anmeldung lesbar")
	}
}

// Older agents and rescue media send no report: the record is kept anyway.
func TestRestoreRecordWithoutReport(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled) VALUES('a1','pc1',?,?)`, sha("geheim"), now())
	res, _ := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,started,updated) VALUES('a1','restore_vm','running','{"snapshot_id":"weg"}',?,?,?)`, now(), now(), now())
	id, _ := res.LastInsertId()
	do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/result", id), `{"success":true,"message":"VM angelegt"}`, map[string]string{"Authorization": "Bearer agent:a1:geheim"})
	recs := s.restoreRecords("", nil, 10)
	if len(recs) != 1 || recs[0].Type != proto.JobRestoreVM || recs[0].TargetHost != "pc1" || recs[0].Report == nil || recs[0].Report.Software == "" {
		t.Fatalf("%+v", recs)
	}
}

// The record names source and target hardware: from the backup, from what
// an older backup's machine reports now, and for a VM moved from Hyper-V to
// Proxmox VE the VM and both hosts.
func TestRestoreRecordSource(t *testing.T) {
	s := testServer(t)
	agent := map[string]string{"Authorization": "Bearer agent:pve:geheim"}
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled) VALUES('pve','PVE01',?,?)`, sha("geheim"), now())
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled,os_version,hardware) VALUES('old','PC-ALT',?,?,'Windows 10 Pro',?)`, sha("x"), now(),
		jsonStr(proto.Hardware{Manufacturer: "HP", Model: "EliteDesk 800 G4", Serial: "CZC123"}))
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled) VALUES('hv','HV01',?,?)`, sha("y"), now())
	add := func(snap repo.Snapshot) {
		s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES(?,?,?)", snap.ID, snap.AgentID, jsonStr(snap))
	}
	add(repo.Snapshot{ID: "neu", AgentID: "old", Hostname: "PC-ALT", Kind: "image", OS: "windows", OSVersion: "Windows 11 Pro 24H2 (26100)",
		Machine: &proto.Hardware{Manufacturer: "Dell Inc.", Model: "OptiPlex 3070", Serial: "30ZGG53"}})
	add(repo.Snapshot{ID: "alt", AgentID: "old", Hostname: "PC-ALT", Kind: "image", OS: "windows"})
	add(repo.Snapshot{ID: "vm", AgentID: "hv", Hostname: "HV01", Kind: proto.KindVM, OS: "windows", OSVersion: "Windows Server 2025 Standard (26100)",
		Machine: &proto.Hardware{Manufacturer: "Supermicro", Model: "SYS-1029P", Serial: "S123"}})
	finish := func(typ, snapID string, report *proto.RestoreReport) restoreRecord {
		t.Helper()
		res, _ := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,started,updated) VALUES('pve',?,'running',?,?,?,?)`,
			typ, jsonStr(map[string]string{"snapshot_id": snapID}), now(), now(), now())
		id, _ := res.LastInsertId()
		do(s, "POST", fmt.Sprintf("/api/agent/jobs/%d/result", id), jsonStr(proto.JobResult{Success: true, Report: report}), agent)
		recs := s.restoreRecords("WHERE job_id=?", []any{id}, 1)
		if len(recs) != 1 || recs[0].SourceInfo == nil {
			t.Fatalf("%s: kein Eintrag mit Quelle: %+v", snapID, recs)
		}
		return recs[0]
	}
	target := &proto.Hardware{Manufacturer: "QEMU", Model: "Standard PC (Q35 + ICH9, 2009)", Virtual: "KVM/QEMU"}

	r := finish(proto.JobRestoreVM, "neu", &proto.RestoreReport{Software: "Bastion-Rettungssystem", Hardware: target,
		Host: &proto.RestoreHost{Name: "PVE01", Kind: "Proxmox VE"}})
	if src := r.SourceInfo; src.Current || src.Hardware.Serial != "30ZGG53" || r.SourceOS != "Windows 11 Pro 24H2 (26100)" || r.Report.Hardware.Virtual != "KVM/QEMU" {
		t.Errorf("Quelle aus dem Backup: %+v / %s", src, r.SourceOS)
	}
	if r = finish(proto.JobRestoreImage, "alt", nil); !r.SourceInfo.Current || r.SourceInfo.Hardware.Serial != "CZC123" || r.SourceOS != "Windows 10 Pro" {
		t.Errorf("älteres Backup ohne Hardware: %+v / %s", r.SourceInfo, r.SourceOS)
	}
	vm := &proto.RestoreSource{Name: "dc01", Kind: "Hyper-V-VM", Hardware: &proto.Hardware{Manufacturer: "Hyper-V", Model: "VM dc01", Threads: 4},
		Host: &proto.RestoreHost{Name: "HV01", Kind: "Hyper-V"}}
	r = finish(proto.JobRestoreVM, "vm", &proto.RestoreReport{Software: "Bastion-Agent", Source: vm, Hardware: target, Host: &proto.RestoreHost{Name: "PVE01", Kind: "Proxmox VE"}})
	if src := r.SourceInfo; src.Name != "dc01" || src.Host.Hardware == nil || src.Host.Hardware.Serial != "S123" || src.Host.Environment == "" ||
		r.Source != "dc01 (Hyper-V-VM auf HV01)" || r.Report.Source != nil {
		t.Errorf("VM von Hyper-V nach Proxmox: %+v %+v / %s", src, src.Host, r.Source)
	}
	csv := do(s, "GET", "/api/restores.csv", "", map[string]string{"Authorization": "Bearer agent:pve:geheim"})
	if csv.Code == 200 {
		t.Error("CSV mit Agent-Zugang abrufbar")
	}
	addUser(s, "admin2", "ein-langes-passwort")
	tok, _ := rescueLogin(t, s, "admin2", "ein-langes-passwort")
	body := do(s, "GET", "/api/restores.csv", "", map[string]string{"Authorization": "Bearer session:" + tok}).Body.String()
	for _, want := range []string{"Quelle Seriennummer", "Ziel Seriennummer", "S123", "30ZGG53", "CZC123", "KVM/QEMU", "Supermicro SYS-1029P"} {
		if !strings.Contains(body, want) {
			t.Errorf("CSV ohne %q", want)
		}
	}
	if lines := strings.Split(strings.TrimSpace(body), "\n"); len(lines) != 4 || strings.Count(lines[0], ";") != strings.Count(lines[3], ";") {
		t.Errorf("CSV-Spalten passen nicht: %d Zeilen", len(lines))
	}
}
