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

// An image can also become a VM on a single Hyper-V host and on Proxmox VE.
func TestImageVMTargets(t *testing.T) {
	s := testServer(t)
	addUser(s, "restoreadmin", "ein-langes-passwort")
	tok, _ := rescueLogin(t, s, "restoreadmin", "ein-langes-passwort")
	admin := map[string]string{"Authorization": "Bearer session:" + tok, "X-Bastion": "1"}
	for id, target := range map[string]hyperv.TargetInfo{
		"hv":  {Kind: "hyperv", ImageVM: true, Switches: []string{"rescue"}},
		"pve": {Kind: "proxmox", ImageVM: true, Bridges: []string{"vmbr0", "vmbr9"}, Storages: []hyperv.Storage{{Name: "local-lvm", Type: "lvmthin"}}},
		"old": {Kind: "proxmox", Bridges: []string{"vmbr9"}},
	} {
		if _, err := s.db.Exec("INSERT INTO agents(id,hostname,last_seen,vm_target,secret_hash) VALUES(?,?,?,?,?)",
			id, id, now(), jsonStr(target), sha("secret")); err != nil {
			t.Fatal(err)
		}
	}
	snap := repo.Snapshot{ID: "img", Hostname: "web01", Kind: "image", OS: "linux",
		Volumes: []repo.Volume{{Key: "/"}, {Key: "/boot/efi"}}, Layout: &layout.Machine{Firmware: "uefi", Disks: []layout.Disk{
			{Style: "gpt", System: true, Size: 20 << 30, Partitions: []layout.Partition{
				{Role: layout.RoleESP, Volume: "/boot/efi", Size: 512 << 20, FS: "vfat"}, {Role: layout.RoleSystem, Volume: "/", Size: 19 << 30, FS: "ext4"}}}}}}
	if _, err := s.db.Exec("INSERT INTO snapshots(id,agent_id,data) VALUES('img','src',?)", jsonStr(snap)); err != nil {
		t.Fatal(err)
	}
	url := "/api/snapshots/img/restore-vm"
	for req, code := range map[string]int{
		`{"agent_id":"hv","recovery_switch":"rescue","cpus":2,"memory_mib":4096}`:                         200,
		`{"agent_id":"pve","recovery_switch":"vmbr9","storage":"local-lvm","cpus":2,"memory_mib":4096}`:   200,
		`{"agent_id":"pve","recovery_switch":"rescue","storage":"local-lvm","cpus":2,"memory_mib":4096}`:  400, // a Hyper-V switch
		`{"agent_id":"old","recovery_switch":"vmbr9","storage":"local-lvm","cpus":2,"memory_mib":4096}`:   400, // agent without image support
		`{"agent_id":"pve","recovery_switch":"vmbr9","csv":"x","cluster":"x","cpus":2,"memory_mib":4096}`: 400,
	} {
		if w := do(s, "POST", url, req, admin); w.Code != code {
			t.Errorf("%s: %d %s", req, w.Code, w.Body)
		}
	}
}

func TestMachineImageBoot(t *testing.T) {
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
	if _, err := s.db.Exec("INSERT INTO snapshots(id,agent_id,data,kind,time) VALUES('img','src',?,'image',20)", jsonStr(snap)); err != nil {
		t.Fatal(err)
	}
	req := `{"source":"src","vm":"@image","target":"hv","recovery_switch":"rescue","clock":"06:30","day":-1,"network":"production","start":true}`
	url := "/api/boot-tests"
	target.BootTest = true
	for _, supported := range []bool{false, true} {
		target.ImageBootTest = supported
		s.db.Exec("UPDATE agents SET vm_target=? WHERE id='hv'", jsonStr(target))
		if w := do(s, "PUT", url, req, admin); (w.Code == 200) != supported {
			t.Fatal(w.Code, w.Body.String())
		}
	}
	if w := do(s, "POST", url, strings.Replace(req, "rescue", "invalid", 1), admin); w.Code != 409 {
		t.Fatal(w.Code)
	}
	if w := do(s, "POST", url, req, admin); w.Code != 200 {
		t.Fatal(w.Code, w.Body.String())
	}
	j, err := s.dispatch("hv")
	var p bootParams
	if err != nil || j == nil || json.Unmarshal(j.Params, &p) != nil || p.GuestID != proto.ImageTest || p.Network != "" || p.Start || p.RecoverySwitch != "rescue" {
		t.Fatal(j, err)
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
