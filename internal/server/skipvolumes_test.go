package server

import (
	"encoding/json"
	"net/http/httptest"
	"strings"
	"testing"

	"bastion/internal/layout"
)

func TestPlanSkipVolumes(t *testing.T) {
	s := testServer(t)
	lay := jsonStr(layout.Machine{OS: "windows", Disks: []layout.Disk{
		{Number: 0, System: true, Partitions: []layout.Partition{{Role: layout.RoleSystem, Mount: "C:", Volume: "C:", Size: 100}}},
		{Number: 1, Partitions: []layout.Partition{{Role: layout.RoleData, Mount: "F:", Volume: "F:", Size: 200}}},
	}})
	if _, err := s.db.Exec(`INSERT INTO agents(id,hostname,os,last_seen,grp,layout) VALUES('pc','pc','windows',?,'',?)`, now(), lay); err != nil {
		t.Fatal(err)
	}
	r := httptest.NewRequest("POST", "/api/plans", strings.NewReader(jsonStr(plan{Name: "Ohne F", Kind: "image",
		Targets: []string{"agent:pc"}, SkipVolumes: []string{"F:", " "}, KeepLast: 1, UseSnapshot: true})))
	w := httptest.NewRecorder()
	s.handlePlanSave(w, r, &user{Name: "test"})
	var res struct{ ID int64 }
	if json.Unmarshal(w.Body.Bytes(), &res); w.Code != 200 {
		t.Fatal(w.Body.String())
	}
	p, err := s.getPlan(res.ID)
	if err != nil || len(p.SkipVolumes) != 1 || p.SkipVolumes[0] != "F:" {
		t.Fatalf("plan: %+v %v", p, err)
	}
	bp, err := s.backupParams(p.ID, "", "pc")
	if err != nil || len(bp.SkipVolumes) != 1 || bp.SkipVolumes[0] != "F:" {
		t.Fatalf("params: %+v %v", bp, err)
	}
	inv, err := s.planInventory()
	if err != nil || len(inv) != 1 || len(inv[0].Volumes) != 2 || !inv[0].Volumes[0].Required || inv[0].Volumes[1].Key != "F:" {
		t.Fatalf("inventory: %+v %v", inv, err)
	}
}
