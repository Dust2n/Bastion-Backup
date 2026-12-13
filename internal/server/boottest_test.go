package server

import (
	"encoding/json"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"bastion/internal/proto"
)

func TestIsolatedBootSchedule(t *testing.T) {
	s := testServer(t)
	_, err := s.db.Exec(`INSERT INTO agents(id,hostname,last_seen,vm_target) VALUES ('p','target',unixepoch(),'{"kind":"proxmox","boot_test":true,"storages":[{"name":"thin"}]}');
 INSERT INTO snapshots(id,agent_id,plan_id,time,kind,data) VALUES
 ('old','host',0,10,'vm','{"volumes":[{"key":"old","root":"id1","fs":"hyperv"}]}'),
 ('new','host',0,20,'vm','{"volumes":[{"key":"renamed","root":"id1","fs":"hyperv"}]}'),
 ('other','host',0,30,'vm','{"volumes":[{"key":"other","root":"id2","fs":"hyperv"}]}');`)
	if err != nil {
		t.Fatal(err)
	}
	body := `{"source":"host","vm":"id1","target":"p","storage":"thin","day":0,"clock":"05:30","network":"vmbr0","vmid":100,"start":true}`
	run := func(method string, want int) {
		w := httptest.NewRecorder()
		s.handleBootTest(w, httptest.NewRequest(method, "/api/boot-tests", strings.NewReader(body)), &user{Name: "test"})
		if w.Code != want {
			t.Fatal(w.Code, w.Body.String())
		}
	}
	run("PUT", 200)
	at := time.Date(2026, 12, 13, 5, 30, 10, 0, time.UTC)
	tick := func(t time.Time) { s.scheduledBootTests(t.Add(-time.Minute), t) }
	tick(at.AddDate(0, 0, -1))
	if len(s.queryJobs("", nil, 5)) != 0 {
		t.Fatal("wrong weekday")
	}
	tick(at)
	tick(at)
	run("POST", 409)
	jobs := s.queryJobs("", nil, 5)
	if len(jobs) != 1 || jobs[0].Type != proto.JobBootTest {
		t.Fatal(jobs)
	}
	j, err := s.dispatch("p")
	if err != nil || j == nil {
		t.Fatal(err)
	}
	var p bootParams
	if json.Unmarshal(j.Params, &p) != nil || p.SnapshotID != "new" || p.Volume != "renamed" || p.GuestID != "id1" || p.Network != "" || p.Start || p.VMID != 0 || p.Storage != "thin" {
		t.Fatal(string(j.Params))
	}
	s.db.Exec("UPDATE jobs SET status='success'")
	s.db.Exec("UPDATE snapshots SET damaged=1 WHERE id='new'")
	run("POST", 409)
	s.db.Exec("UPDATE snapshots SET damaged=0")
	s.db.Exec("UPDATE agents SET vm_target='{}'")
	run("POST", 409)
	run("DELETE", 200)
	tick(at.AddDate(0, 0, 7))
	if len(s.queryJobs("", nil, 5)) != 1 {
		t.Fatal("removed schedule ran")
	}
}

func TestMachineCheck(t *testing.T) {
	s := testServer(t)
	rule := bootRule{Source: "a1", VM: "@check-files"}
	if _, err := s.queueBootTest(rule, "test"); err == nil {
		t.Fatal("missing backup accepted")
	}
	for _, id := range []string{"old", "latest"} {
		addSnapshot(t, s, id, 0, s.defaultStorage(), []byte(id))
	}
	if _, err := s.db.Exec("INSERT INTO snapshots(id,agent_id,kind,time) VALUES('vm','a1','vm',unixepoch()+20),('other','a2','files',unixepoch()+50)"); err != nil {
		t.Fatal(err)
	}
	scopes := s.machineTestScopes("a1")
	if !scopes["@check-files"] || !scopes["@check-vm"] || scopes["@image"] {
		t.Fatal(scopes)
	}
	id, err := s.queueBootTest(rule, "test")
	if err != nil {
		t.Fatal(err)
	}
	if st, msg := waitJob(t, s, id); st != "success" {
		t.Fatal(st, msg)
	}
	var snap string
	if err = s.db.QueryRow("SELECT snapshot_id FROM jobs WHERE id=? AND type='verify' AND json_extract(params,'$.source')='a1' AND json_extract(params,'$.vm')='@check-files'", id).Scan(&snap); err != nil || snap != "latest" {
		t.Fatal(snap, err)
	}
}
