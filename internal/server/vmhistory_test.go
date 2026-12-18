package server

import (
	"encoding/json"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"bastion/internal/hyperv"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

func TestVMHistoryDispatchAndInventory(t *testing.T) {
	s := testServer(t)
	if _, err := s.db.Exec("INSERT INTO agents(id,hostname,last_seen) VALUES('host','hv',?)", now()); err != nil {
		t.Fatal(err)
	}
	s.saveVMs("host", []hyperv.VM{{ID: "one", Name: "SQL"}})
	p := saveSelection(t, s, "image", []string{"vm:host:one"})
	if n := s.queuePlan(p, "test", true); n != 1 {
		t.Fatal(n)
	}
	job, err := s.dispatch("host")
	if err != nil || job == nil {
		t.Fatal("dispatch", err)
	}
	if strings.Contains(string(job.Params), "selected_vm_id") {
		t.Fatal("server tracking field sent to agent")
	}
	if _, err := s.db.Exec("UPDATE jobs SET status='failed',finished=? WHERE id=?", now(), job.ID); err != nil {
		t.Fatal(err)
	}
	s.saveVMs("host", []hyperv.VM{{ID: "one", Name: "SQL-renamed"}, {ID: "two", Name: "SQL"}})
	vol := repo.Volume{FS: "hyperv", Root: "one", Key: "SQL", Size: 8192}
	data := jsonStr(map[string]any{"volumes": []repo.Volume{vol}})
	if _, err := s.db.Exec("INSERT INTO snapshots(id,agent_id,time,kind,data,verified,verify_ok,storage_id) VALUES('snap','host',?,'vm',?,?,1,3)", now()-86400, data, now()); err != nil {
		t.Fatal(err)
	}
	u := &user{Name: "view"}
	get := func(query string) []vmRow {
		t.Helper()
		w := httptest.NewRecorder()
		s.handleAgents(w, httptest.NewRequest("GET", "/api/agents?health=1"+query, nil), u)
		var result struct {
			Agents []agentRow
			At     int64
		}
		if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &result) != nil || len(result.Agents) != 1 || result.At == 0 {
			t.Fatal(w.Body.String())
		}
		return result.Agents[0].VMs
	}
	for _, v := range get("") {
		if v.History != nil {
			t.Fatal("history is opt-in")
		}
	}
	list := get("&history=1")
	if len(list) != 2 || list[0].History != nil || list[1].ID != "one" || len(list[1].History) != 2 ||
		list[1].History[0].Snapshot != "snap" || list[1].History[1].FailedJob != job.ID {
		t.Fatalf("guest history after rename: %+v", list)
	}
	r := httptest.NewRequest("GET", "/api/agents/host/vms/one", nil)
	r.SetPathValue("id", "host")
	r.SetPathValue("vm", "one")
	w := httptest.NewRecorder()
	s.handleVM(w, r, u)
	var detail struct{ Backups []vmBackup }
	if json.Unmarshal(w.Body.Bytes(), &detail) != nil || len(detail.Backups) != 1 {
		t.Fatal(w.Body.String())
	}
	if b := detail.Backups[0]; b.Volume != "SQL" || b.StorageID != 3 || b.Verified == 0 || b.Damaged {
		t.Fatalf("incomplete restore point: %+v", b)
	}
}

func TestVMHistory(t *testing.T) {
	s := testServer(t)
	const day = 86400
	at := time.Date(2026, 12, 18, 0, 10, 0, 0, time.UTC).Unix()
	for _, host := range []string{"a", "b"} {
		s.saveVMs(host, []hyperv.VM{{ID: "vm1", Name: "ERP", Source: "vmware"}, {ID: "vm2", Name: "Mail"}})
	}
	bp := &proto.BackupParams{Kind: proto.KindVM, Paths: []string{"ERP"}}
	if got := s.singleVMID("a", bp); got != "vm1" {
		t.Fatal(got)
	}
	bp.Paths = append(bp.Paths, "Mail")
	if s.singleVMID("a", bp) != "" {
		t.Fatal("multi-guest job mapped to one VM")
	}
	s.saveVMs("a", []hyperv.VM{{ID: "vm1", Name: "Renamed", Source: "vmware"}, {ID: "vm2", Name: "Mail"}, {ID: "vm3", Name: "mail"}})
	bp.Paths = []string{"mail"}
	if s.singleVMID("a", bp) != "" {
		t.Fatal("ambiguous VM name")
	}
	fail := func(id int, when int64, params string) {
		t.Helper()
		if _, err := s.db.Exec(`INSERT INTO jobs(id,agent_id,type,status,finished,params) VALUES(?,'a','backup','failed',?,?)`, id, when, params); err != nil {
			t.Fatal(err)
		}
	}
	fail(1, at-20, `{"selected_vm_id":"vm1"}`)
	fail(2, at-12, `{"selected_vm_id":"vm1"}`)
	fail(3, at-8, `{"kind":"vm","paths":["Renamed"]}`)
	fail(4, at-day-50, `{"selected_vm_id":"vm1"}`)
	fail(5, at-14*day, `{"selected_vm_id":"vm1"}`)
	points := map[[2]string][]vmBackup{
		{"a", "vm1"}: {{SnapshotID: "a", Time: at - 40}, {SnapshotID: "b", Time: at - day - 10}, {SnapshotID: "c", Time: at - 13*day, Damaged: true}, {SnapshotID: "expired", Time: at - 14*day}},
	}
	vms := s.inventoryVMs("", points)
	if err := s.fillVMHistory(vms, points, at); err != nil {
		t.Fatal(err)
	}
	for host, list := range vms {
		for _, v := range list {
			d := v.History
			if host != "a" || v.ID != "vm1" {
				if len(d) != 0 {
					t.Fatalf("unrelated guest %+v", v)
				}
				continue
			}
			if v.Source != "vmware" || len(d) != 3 || !d[0].Damaged || d[1].Snapshot != "b" || d[1].Failures != 1 || d[1].LastFailure != 4 || d[2].FailedJob != 2 || d[2].Failures != 2 || d[2].Snapshot != "" || v.LastBackup != at-40 {
				t.Fatalf("unexpected history %+v", v)
			}
		}
	}
	if len(vms["a"]) != 3 || len(vms["b"]) != 2 {
		t.Fatal("missing inventory")
	}
}
