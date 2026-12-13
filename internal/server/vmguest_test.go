package server

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	"bastion/internal/hyperv"
	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

func TestImageVMJob(t *testing.T) {
	s := testServer(t)
	addUser(s, "restoreadmin", "ein-langes-passwort")
	tok, _ := rescueLogin(t, s, "restoreadmin", "ein-langes-passwort")
	admin := map[string]string{"Authorization": "Bearer session:" + tok, "X-Bastion": "1"}
	host := map[string]string{"Authorization": "Bearer agent:hv:secret"}
	target := hyperv.TargetInfo{Kind: "hyperv", Cluster: "lab", ImageVM: true,
		CSVs: []hyperv.CSV{{ID: "csv1", Free: 1 << 40}}, Switches: []string{"rescue"}}
	if _, err := s.db.Exec("INSERT INTO agents(id,hostname,last_seen,vm_target,secret_hash) VALUES('hv','HV01',?,?,?)",
		now(), jsonStr(target), sha("secret")); err != nil {
		t.Fatal(err)
	}
	snap := repo.Snapshot{ID: "img", Hostname: "bastion-w01", Kind: "image", OS: "windows",
		Volumes: []repo.Volume{{Key: "C:"}}, Layout: &layout.Machine{Firmware: "bios", Disks: []layout.Disk{
			{Style: "mbr", Size: 64 << 30, Partitions: []layout.Partition{{Role: layout.RoleSystem, Volume: "C:", Size: 63 << 30}}}}}}
	if _, err := s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES('img','src',?)", jsonStr(snap)); err != nil {
		t.Fatal(err)
	}
	req := `{"agent_id":"hv","cluster":"lab","csv":"csv1","recovery_switch":"rescue","cpus":4,"memory_mib":8192}`
	url := "/api/snapshots/img/restore-vm"
	for _, bad := range []string{"csv1", "lab", "rescue"} {
		if w := do(s, "POST", url, strings.Replace(req, bad, "invalid", 1), admin); w.Code != 400 {
			t.Fatalf("ungültiges Ziel %s: %d %s", bad, w.Code, w.Body)
		}
	}
	if w := do(s, "POST", url, req, admin); w.Code != 200 {
		t.Fatalf("Auftrag: %d %s", w.Code, w.Body)
	}
	j, err := s.dispatch("hv")
	if err != nil || j == nil || !strings.Contains(string(j.Params), "bastion-w01-restore") {
		t.Fatalf("Auftrag: %+v %v", j, err)
	}
	base := fmt.Sprintf("/api/agent/jobs/%d/", j.ID)
	w := do(s, "POST", base+"guest", "", host)
	var ticket proto.RestoreTicket
	if json.Unmarshal(w.Body.Bytes(), &ticket) != nil || !ticket.ImageVM || ticket.Token == "" || ticket.SnapshotID != snap.ID {
		t.Fatalf("Ticket: %d", w.Code)
	}
	guest := map[string]string{"Authorization": "Bearer restore:" + ticket.Token}
	if do(s, "GET", base+"guest", "", guest).Code != 403 || do(s, "POST", base+"guest", "", host).Code != 409 {
		t.Fatal("Ticket konnte erneut angefordert oder als Agent verwendet werden")
	}
	if w := do(s, "GET", "/api/agent/chunks/"+strings.Repeat("a", 64), "", guest); w.Code != 403 {
		t.Fatalf("fremder Block nicht abgewiesen: %d", w.Code)
	}
	do(s, "POST", base+"progress", `{"percent":73}`, guest)
	do(s, "POST", base+"result", `{"success":true}`, guest)
	var state proto.GuestState
	w = do(s, "GET", base+"guest", "", host)
	if json.Unmarshal(w.Body.Bytes(), &state) != nil || state.Progress.Percent != 73 || state.Result == nil || !state.Result.Success {
		t.Fatalf("Gaststatus: %d %s", w.Code, w.Body)
	}
	if do(s, "GET", "/api/rescue/info", "", guest).Code == 200 {
		t.Fatal("Ticket nach Ende gültig")
	}
	do(s, "POST", base+"result", `{"success":false,"message":"Clusterrolle fehlgeschlagen"}`, host)
	var status string
	s.db.QueryRow("SELECT status FROM jobs WHERE id=?", j.ID).Scan(&status)
	if status != "failed" {
		t.Fatalf("Host-Ergebnis fehlt: %s", status)
	}
}
