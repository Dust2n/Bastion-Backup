package server

import (
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"strings"
	"testing"

	"bastion/internal/hyperv"
	"bastion/internal/proto"
)

func saveSelection(t *testing.T, s *Server, kind string, targets []string) *plan {
	t.Helper()
	r := httptest.NewRequest("POST", "/api/plans", strings.NewReader(jsonStr(plan{Name: "Test", Kind: kind, Targets: targets, KeepLast: 1, UseSnapshot: true})))
	w := httptest.NewRecorder()
	s.handlePlanSave(w, r, &user{Name: "test"})
	var result struct{ ID int64 }
	if err := json.Unmarshal(w.Body.Bytes(), &result); err != nil || w.Code != 200 {
		t.Fatal(w.Body.String())
	}
	p, err := s.getPlan(result.ID)
	if err != nil {
		t.Fatal(err)
	}
	return p
}

func TestMixedImagePlan(t *testing.T) {
	s := testServer(t)
	for _, id := range []string{"hv1", "hv2", "pc"} {
		if _, err := s.db.Exec(`INSERT INTO agents(id,hostname,last_seen,grp) VALUES(?,?,?,'group')`, id, id, now()); err != nil {
			t.Fatal(err)
		}
	}
	s.saveVMs("hv1", []hyperv.VM{{ID: "one", Name: "SQL"}, {ID: "two", Name: "Mail"}})
	s.saveVMs("hv2", []hyperv.VM{{ID: "one", Name: "SQL"}, {ID: "two", Name: "Mail"}})
	p := saveSelection(t, s, "image", []string{"agent:pc", "agent:hv1", "vm:hv1:one", "vm:hv2:two"})
	inventory, err := s.planInventory()
	if err != nil {
		t.Fatal(err)
	}
	if a, v := p.counts(inventory); a != 2 || v != 2 {
		t.Fatalf("agents=%d guests=%d", a, v)
	}
	if len(s.vmPlansOf(vmRow{ID: "one", AgentID: "hv1", Name: "SQL"})) != 1 || len(s.vmPlansOf(vmRow{ID: "one", AgentID: "hv2", Name: "SQL"})) != 0 {
		t.Fatal("wrong VM membership")
	}
	if names := s.planNamesByAgent(); len(names["hv1"]) != 1 || len(names["hv2"]) != 0 {
		t.Fatalf("wrong host membership: %v", names)
	}
	if n := s.queuePlan(p, "test", true); n != 4 {
		t.Fatalf("queued %d", n)
	}
	if n := s.queuePlan(p, "test", false); n != 0 {
		t.Fatalf("queued duplicates: %d", n)
	}
	s.saveVMs("hv1", []hyperv.VM{{ID: "one", Name: "SQL-renamed"}, {ID: "two", Name: "Mail"}})
	for _, c := range []struct{ id, kind, path string }{{"hv1", "image", ""}, {"hv1", "vm", "SQL-renamed"}, {"hv2", "vm", "Mail"}, {"pc", "image", ""}} {
		j, err := s.dispatch(c.id)
		if err != nil || j == nil {
			t.Fatalf("%v: %v", c, err)
		}
		var bp proto.BackupParams
		if json.Unmarshal(j.Params, &bp) != nil || bp.Kind != c.kind || strings.Join(bp.Paths, ",") != c.path || bp.PlanID != p.ID {
			t.Fatalf("%v got %s", c, j.Params)
		}
		s.db.Exec("UPDATE jobs SET status='success' WHERE id=?", j.ID)
	}
	for _, kind := range []string{"image", "vm"} {
		for i := 1; i <= 2; i++ {
			if _, err := s.db.Exec(`INSERT INTO snapshots(id,agent_id,plan_id,time,kind) VALUES(?,'hv1',?,?,?)`, fmt.Sprint(kind, i), p.ID, i, kind); err != nil {
				t.Fatal(err)
			}
		}
	}
	s.applyRetention("hv1", p.ID, "vm2")
	var left string
	s.db.QueryRow("SELECT group_concat(id) FROM (SELECT id FROM snapshots WHERE deleted=0 ORDER BY id)").Scan(&left)
	if left != "image1,image2,vm2" {
		t.Fatalf("retention affected wrong snapshots: %s", left)
	}
}

func TestImageGuestSelectionSafety(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,last_seen) VALUES('host','hv',?)`, now())
	p := saveSelection(t, s, "image", []string{"vm:host:first"})
	if _, err := s.backupParams(p.ID, `{"kind":"vm"}`, "host"); err == nil {
		t.Fatal("missing guest would back up all VMs")
	}
	if _, err := s.backupParams(p.ID, `{"kind":"image"}`, "host"); err == nil {
		t.Fatal("guest-only plan backed up host")
	}
	s.saveVMs("host", []hyperv.VM{{ID: "first", Name: "SQL"}, {ID: "second", Name: "sql"}})
	if _, err := s.guestNames(p, "host"); err == nil {
		t.Fatal("ambiguous VM name")
	}
	all := saveSelection(t, s, "image", []string{"vm:host:*"})
	if bp, err := s.backupParams(all.ID, `{"kind":"vm"}`, "host"); err != nil || bp.Kind != "vm" || len(bp.Paths) > 0 {
		t.Fatalf("explicit all VMs failed: %v %v", bp, err)
	}
	legacy := saveSelection(t, s, "vm", []string{"agent:host"})
	s.db.Exec(`UPDATE plans SET paths='["SQL"]' WHERE id=?`, legacy.ID)
	if bp, err := s.backupParams(legacy.ID, "{}", "host"); err != nil || bp.Kind != "vm" || strings.Join(bp.Paths, ",") != "SQL" {
		t.Fatalf("legacy plan: %v %v", bp, err)
	}
	r := httptest.NewRequest("POST", "/api/plans", strings.NewReader(`{"name":"bad","kind":"files","paths":["/root"],"targets":["vm:host:first"]}`))
	w := httptest.NewRecorder()
	s.handlePlanSave(w, r, &user{Name: "test"})
	if w.Code != 400 {
		t.Fatalf("expected rejection, got %d", w.Code)
	}
}

func TestLargePlanSelection(t *testing.T) {
	s := testServer(t)
	var targets = []string{"group:office"}
	tx, err := s.db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 260; i++ {
		id := fmt.Sprintf("pc%03d", i)
		if _, err := tx.Exec(`INSERT INTO agents(id,hostname,grp,last_seen) VALUES(?,?,'office',?)`, id, id, now()); err != nil {
			t.Fatal(err)
		}
		targets = append(targets, "agent:"+id)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	p := saveSelection(t, s, "image", targets)
	if len(p.Targets) != 261 || len(s.planRuns(p, true)) != 260 {
		t.Fatal("lost or duplicated targets")
	}
}

func TestManualImagePlanScopes(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,last_seen) VALUES('host','hv',?)`, now())
	s.saveVMs("host", []hyperv.VM{{ID: "a", Name: "A"}, {ID: "b", Name: "B"}})
	p := saveSelection(t, s, "image", []string{"vm:host:a"})
	run := func(guest bool) int {
		body := fmt.Sprintf(`{"plan_id":%d,"guest_plan":%t}`, p.ID, guest)
		req := httptest.NewRequest("POST", "/api/agents/host/backup", strings.NewReader(body))
		req.SetPathValue("id", "host")
		w := httptest.NewRecorder()
		s.handleAgentBackup(w, req, &user{Name: "test"})
		return w.Code
	}
	if run(false) != 400 || run(true) != 200 || run(true) != 409 {
		t.Fatal("manual host/guest job scopes or duplicate check")
	}
	j, err := s.dispatch("host")
	if err != nil || j == nil {
		t.Fatalf("dispatch failed: %v", err)
	}
	var bp proto.BackupParams
	if json.Unmarshal(j.Params, &bp) != nil || bp.Kind != "vm" || strings.Join(bp.Paths, ",") != "A" {
		t.Fatalf("unexpected guest scope: %s", j.Params)
	}
}
