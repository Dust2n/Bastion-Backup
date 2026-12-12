package server

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"bastion/internal/agent"
	"bastion/internal/client"
	"bastion/internal/hyperv"
	"bastion/internal/proto"
)

// TestVMBackupEndToEnd backs up the VMs of a simulated Hyper-V host
// through a real server and agent, then restores the disks.
func TestVMBackupEndToEnd(t *testing.T) {
	if testing.Short() {
		t.Skip("Ende-zu-Ende-Test")
	}
	s := testServer(t)
	ts := httptest.NewTLSServer(s.Handler())
	defer ts.Close()

	// dc01: 6.5 MiB disk (last block shorter than 1 MiB), mostly random;
	// web01: system disk with a zero area plus a data disk
	rnd := func(n int) []byte { b := make([]byte, n); rand.Read(b); return b }
	dc := rnd(6<<20 + 512<<10)
	webSys := append(rnd(3<<20), make([]byte, 5<<20)...)
	webData := rnd(2 << 20)
	host := hyperv.NewMemoryHost()
	host.Add(hyperv.VM{ID: "11111111-0000-0000-0000-000000000001", Name: "dc01", State: "Running", Generation: 2, CPUs: 2, MemoryStartup: 4 << 30,
		NICs:  []hyperv.NIC{{Name: "LAN", Switch: "extern", MAC: "00155D000101"}},
		Disks: []hyperv.Disk{{Path: `D:\VMs\dc01\dc01.vhdx`, Controller: "SCSI", Size: int64(len(dc))}}},
		map[string][]byte{`D:\VMs\dc01\dc01.vhdx`: dc})
	host.Add(hyperv.VM{ID: "11111111-0000-0000-0000-000000000002", Name: "web01", State: "Running", Generation: 2, CPUs: 4, MemoryStartup: 8 << 30,
		Disks: []hyperv.Disk{
			{Path: `D:\VMs\web01\system.vhdx`, Controller: "SCSI", Location: 0},
			{Path: `E:\Daten\web01\daten.vhdx`, Controller: "SCSI", Location: 1},
		}},
		map[string][]byte{`D:\VMs\web01\system.vhdx`: webSys, `E:\Daten\web01\daten.vhdx`: webData})

	resp, code := enroll(t, s, s.createToken("t", "", 0, 0, 1), "hv01", nil)
	if code != 200 {
		t.Fatalf("Anmeldung: %d", code)
	}
	cfg := &agent.Config{Server: ts.URL, Fingerprint: client.Fingerprint(ts.Certificate().Raw),
		AgentID: resp.AgentID, Secret: resp.Secret, SigningKey: resp.SigningKey, VMHost: host,
		// explicit: the tests may run on a real Proxmox host
		VMTarget: hyperv.NewMemoryTarget("hyperv")}
	ctx, stop := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		agent.New(cfg, log.New(io.Discard, "", 0)).Run(ctx)
		close(done)
	}()
	defer func() {
		stop()
		select {
		case <-done:
		case <-time.After(10 * time.Second):
		}
	}()

	var wait func(id int64, typ string, wantOK bool) (string, string)
	run := func(typ string, params any, wantOK bool) (string, string) {
		t.Helper()
		id, err := s.enqueue(resp.AgentID, 0, typ, params, "test")
		if err != nil {
			t.Fatal(err)
		}
		return wait(id, typ, wantOK)
	}
	wait = func(id int64, typ string, wantOK bool) (string, string) {
		t.Helper()
		deadline := time.Now().Add(90 * time.Second)
		for time.Now().Before(deadline) {
			var status, msg, snap, logText string
			s.db.QueryRow(`SELECT status,message,snapshot_id,log FROM jobs WHERE id=?`, id).Scan(&status, &msg, &snap, &logText)
			switch status {
			case "success", "failed", "canceled":
				if (status == "success") != wantOK {
					t.Fatalf("%s: %s %s\n%s", typ, status, msg, logText)
				}
				return snap, msg
			}
			time.Sleep(100 * time.Millisecond)
		}
		t.Fatalf("%s: Zeitlimit", typ)
		return "", ""
	}
	st, _ := s.storeByID(0)

	// 1. all VMs
	snap1, _ := run(proto.JobBackup, proto.BackupParams{Kind: proto.KindVM}, true)
	if host.Pending() != 0 {
		t.Errorf("%d Checkpoints nicht entfernt", host.Pending())
	}
	// progress: every disk counts once, also when List already knew its size
	var total int64
	s.db.QueryRow(`SELECT total FROM jobs WHERE snapshot_id=?`, snap1).Scan(&total)
	if want := int64(len(dc) + len(webSys) + len(webData)); total != want {
		t.Errorf("Fortschritt: Gesamtgröße %d, erwartet %d", total, want)
	}
	sn, err := s.loadSnapshot(snap1)
	if err != nil {
		t.Fatal(err)
	}
	if sn.Kind != proto.KindVM || len(sn.Volumes) != 2 || sn.Volumes[0].Key != "dc01" || sn.Volumes[1].Key != "web01" {
		t.Fatalf("Backup: Art %q, Volumes %+v", sn.Kind, sn.Volumes)
	}
	if m, err := missingChunks(sn, st); err != nil || m != 0 {
		t.Errorf("%d Chunks fehlen, %v", m, err)
	}
	if got := sn.Volumes[1].Size; got != int64(len(webSys)+len(webData)) {
		t.Errorf("web01: Größe %d", got)
	}

	// 2. a running VM changes one block: only that block is new
	before := chunkCount(st)
	host.Write(`D:\VMs\dc01\dc01.vhdx`, 3<<20+100, []byte("geänderter Sektor"))
	snap2, _ := run(proto.JobBackup, proto.BackupParams{Kind: proto.KindVM, Paths: []string{"DC01"}}, true)
	sn2, _ := s.loadSnapshot(snap2)
	if len(sn2.Volumes) != 1 || sn2.Volumes[0].Key != "dc01" {
		t.Fatalf("Auswahl per Name: %+v", sn2.Volumes)
	}
	// changed block + tree; vm.json is inline
	if added := chunkCount(st) - before; added > 2 {
		t.Errorf("geänderter Block hat %d neue Chunks erzeugt", added)
	}

	// the host reported its VMs: each one is listed with its own backups
	addUser(s, "vmadmin", "ein-langes-passwort")
	tok, _ := rescueLogin(t, s, "vmadmin", "ein-langes-passwort")
	auth := map[string]string{"Authorization": "Bearer session:" + tok}
	vmsOf := func() map[string]vmRow {
		t.Helper()
		w := do(s, "GET", "/api/agents", "", auth)
		var agents []agentRow
		json.Unmarshal(w.Body.Bytes(), &agents)
		out := map[string]vmRow{}
		for _, a := range agents {
			if a.ID == resp.AgentID {
				for _, v := range a.VMs {
					out[v.Name] = v
				}
			}
		}
		return out
	}
	vms := vmsOf()
	if len(vms) != 2 || vms["dc01"].Backups != 2 || vms["web01"].Backups != 1 || vms["dc01"].Consistency != "application" ||
		vms["dc01"].DiskBytes != int64(len(dc)) || vms["web01"].Disks != 2 || vms["dc01"].LastBackup == 0 {
		t.Fatalf("VMs beim Rechner: %+v", vms)
	}

	// back up one VM only, without a plan
	w := do(s, "POST", "/api/agents/"+resp.AgentID+"/backup", `{"vms":["web01"]}`, map[string]string{"Authorization": "Bearer session:" + tok, "X-Bastion": "1"})
	var jr struct {
		JobID int64 `json:"job_id"`
	}
	if json.Unmarshal(w.Body.Bytes(), &jr); w.Code != 200 || jr.JobID == 0 {
		t.Fatalf("einzelne VM sichern: %d %s", w.Code, w.Body)
	}
	snapWeb, _ := wait(jr.JobID, proto.JobBackup, true)
	if sn, _ := s.loadSnapshot(snapWeb); sn == nil || len(sn.Volumes) != 1 || sn.Volumes[0].Key != "web01" || sn.PlanID != 0 {
		t.Fatalf("einzelne VM: %+v", sn)
	}
	w = do(s, "GET", "/api/agents/"+resp.AgentID+"/vms/"+vms["web01"].ID, "", auth)
	var detail struct {
		VM      vmRow      `json:"vm"`
		Info    hyperv.VM  `json:"info"`
		Backups []vmBackup `json:"backups"`
	}
	json.Unmarshal(w.Body.Bytes(), &detail)
	if w.Code != 200 || len(detail.Backups) != 2 || detail.Backups[0].SnapshotID != snapWeb || detail.Info.CPUs != 4 || len(detail.Info.NICs) != 0 {
		t.Fatalf("VM-Seite: %d %+v", w.Code, detail)
	}

	// a VM removed from the host stays listed while it has backups
	s.saveVMs(resp.AgentID, []hyperv.VM{{ID: vms["dc01"].ID, Name: "dc01", State: "Running"}, {ID: "neu", Name: "test", State: "Off"}})
	s.saveVMs(resp.AgentID, []hyperv.VM{{ID: vms["dc01"].ID, Name: "dc01", State: "Running"}})
	if vms := vmsOf(); len(vms) != 2 || vms["web01"].Gone == 0 || vms["dc01"].Gone != 0 {
		t.Fatalf("entfernte VMs: %+v", vms)
	}

	// 3. restore: disks bit-identical, vm.json describes the VM
	dcNow := bytes.Clone(dc)
	copy(dcNow[3<<20+100:], "geänderter Sektor")
	for _, c := range []struct {
		snap, vm string
		want     map[string][]byte
	}{
		{snap1, "dc01", map[string][]byte{"disks/scsi0-0_dc01.raw": dc}},
		{snap2, "dc01", map[string][]byte{"disks/scsi0-0_dc01.raw": dcNow}},
		{snap1, "web01", map[string][]byte{"disks/scsi0-0_system.raw": webSys, "disks/scsi0-1_daten.raw": webData}},
	} {
		target := filepath.Join(t.TempDir(), c.vm)
		run(proto.JobRestoreFiles, proto.RestoreFilesParams{SnapshotID: c.snap, Volume: c.vm, Target: target, Overwrite: "always"}, true)
		got := readTree(t, target)
		for name, data := range c.want {
			if g, ok := got[name]; !ok {
				t.Errorf("%s/%s fehlt (%v)", c.vm, name, keys(got))
			} else if g != string(data) {
				t.Errorf("%s/%s hat anderen Inhalt", c.vm, name)
			}
		}
		var meta agent.VMMeta
		if err := json.Unmarshal([]byte(got["vm.json"]), &meta); err != nil {
			t.Fatalf("%s: vm.json: %v", c.vm, err)
		}
		if meta.VM.Name != c.vm || meta.Consistency != "application" || len(meta.VM.Disks) != len(c.want) || meta.VM.Disks[0].Size == 0 {
			t.Errorf("%s: vm.json %+v", c.vm, meta)
		}
	}

	// 3b. restore as VM on another host (Proxmox): the disks go straight
	// into the new VM, the settings come from vm.json
	pve := hyperv.NewMemoryTarget("proxmox")
	resp2, code := enroll(t, s, s.createToken("t2", "", 0, 0, 1), "pve01", nil)
	if code != 200 {
		t.Fatalf("Anmeldung pve01: %d", code)
	}
	cfg2 := &agent.Config{Server: ts.URL, Fingerprint: cfg.Fingerprint, AgentID: resp2.AgentID, Secret: resp2.Secret,
		SigningKey: resp2.SigningKey, VMTarget: pve}
	done2 := make(chan struct{})
	go func() {
		agent.New(cfg2, log.New(io.Discard, "", 0)).Run(ctx)
		close(done2)
	}()
	defer func() {
		stop()
		select {
		case <-done2:
		case <-time.After(10 * time.Second):
		}
	}()
	adm := map[string]string{"Authorization": "Bearer session:" + tok, "X-Bastion": "1"}
	for deadline := time.Now().Add(30 * time.Second); ; {
		var targets []vmTargetRow
		json.Unmarshal(do(s, "GET", "/api/vm-targets", "", auth).Body.Bytes(), &targets)
		found := false
		for _, x := range targets {
			found = found || (x.AgentID == resp2.AgentID && x.Target.Kind == "proxmox" && len(x.Target.Storages) == 1)
		}
		if found {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("pve01 meldet sich nicht als VM-Ziel: %+v", targets)
		}
		time.Sleep(100 * time.Millisecond)
	}
	restoreVM := func(body string, wantCode int) int64 {
		t.Helper()
		w := do(s, "POST", "/api/snapshots/"+snap1+"/restore-vm", body, adm)
		var r struct {
			JobID int64 `json:"job_id"`
		}
		json.Unmarshal(w.Body.Bytes(), &r)
		if w.Code != wantCode {
			t.Fatalf("restore-vm %s: %d %s", body, w.Code, w.Body)
		}
		return r.JobID
	}
	restoreVM(`{"agent_id":"`+resp2.AgentID+`","volume":"web01"}`, 400)                                         // no storage
	restoreVM(`{"agent_id":"`+resp2.AgentID+`","volume":"web01","storage":"local-lvm","network":"vmbr9"}`, 400) // unknown bridge
	restoreVM(`{"agent_id":"`+resp2.AgentID+`","volume":"gibtsnicht","storage":"local-lvm"}`, 400)
	restoreVM(`{"agent_id":"gibtsnicht","volume":"web01","storage":"local-lvm"}`, 400)
	jid := restoreVM(`{"agent_id":"`+resp2.AgentID+`","volume":"web01","storage":"local-lvm","network":"vmbr0","start":true}`, 200)
	_, msg := wait(jid, proto.JobRestoreVM, true)
	if len(pve.VMs) != 1 {
		t.Fatalf("Proxmox: %d VMs angelegt (%s)", len(pve.VMs), msg)
	}
	got := pve.VMs[0]
	if !got.Finished || got.Aborted || got.Opt.Name != "web01-restore" || got.Opt.Storage != "local-lvm" || got.Opt.Network != "vmbr0" ||
		!got.Opt.Start || got.VM.CPUs != 4 || got.VM.MemoryStartup != 8<<30 || len(got.VM.Disks) != 2 {
		t.Fatalf("Proxmox-VM: %+v", got)
	}
	if !bytes.Equal(got.Disks[`D:\VMs\web01\system.vhdx`], webSys) || !bytes.Equal(got.Disks[`E:\Daten\web01\daten.vhdx`], webData) {
		t.Errorf("Platten der neuen VM weichen ab (%v)", keys2(got.Disks))
	}
	// a failure at the end removes everything again
	pve.Fail = errors.New("qm: kaputt")
	jid = restoreVM(`{"agent_id":"`+resp2.AgentID+`","volume":"dc01","name":"dc01-neu","storage":"local-lvm"}`, 200)
	if _, msg := wait(jid, proto.JobRestoreVM, false); !strings.Contains(msg, "kaputt") || len(pve.VMs) != 2 || !pve.VMs[1].Aborted {
		t.Errorf("Fehler am Ende: %s, %+v", msg, pve.VMs[1])
	}
	pve.Fail = nil
	// on the Hyper-V host itself, with the switch and a name of its own
	jid = restoreVM(`{"agent_id":"`+resp.AgentID+`","volume":"dc01","name":"dc01-test","network":"extern","keep_mac":true}`, 200)
	wait(jid, proto.JobRestoreVM, true)
	hvT := cfg.VMTarget.(*hyperv.MemoryTarget)
	if len(hvT.VMs) != 1 || hvT.VMs[0].Opt.Name != "dc01-test" || !hvT.VMs[0].Opt.KeepMAC || hvT.VMs[0].Opt.Storage != "" ||
		len(hvT.VMs[0].VM.NICs) != 1 || !bytes.Equal(hvT.VMs[0].Disks[`D:\VMs\dc01\dc01.vhdx`], dc) {
		t.Errorf("Hyper-V-VM: %+v", hvT.VMs)
	}

	// 3c. a VM onto any machine through the rescue media: a job with a
	// code, the rescue system learns which VM to write
	media := func(body string, want int) (int64, string) {
		t.Helper()
		w := do(s, "POST", "/api/snapshots/"+snap1+"/restore-image", body, adm)
		var r struct {
			JobID int64  `json:"job_id"`
			Code  string `json:"code"`
		}
		json.Unmarshal(w.Body.Bytes(), &r)
		if w.Code != want {
			t.Fatalf("restore-image %s: %d %s", body, w.Code, w.Body)
		}
		return r.JobID, r.Code
	}
	media(`{"volume":"web01"}`, 400) // live would reboot the Hyper-V host
	media(`{"mode":"media","volume":"gibtsnicht"}`, 400)
	mjob, mcode := media(`{"mode":"media","volume":"web01"}`, 200)
	var mstatus string
	s.db.QueryRow(`SELECT status FROM jobs WHERE id=?`, mjob).Scan(&mstatus)
	if mstatus != "waiting" || mcode == "" {
		t.Fatalf("Auftrag fürs Rettungsmedium: %s, Code %q", mstatus, mcode)
	}
	w = do(s, "POST", "/api/rescue/code", `{"code":"`+mcode+`"}`, nil)
	var rinfo proto.RestoreInfo
	json.Unmarshal(w.Body.Bytes(), &rinfo)
	if w.Code != 200 || rinfo.Volume != "web01" || rinfo.JobID != mjob || rinfo.Snapshot == nil || rinfo.Snapshot.Kind != proto.KindVM || rinfo.Token == "" {
		t.Fatalf("Code einlösen: %d %+v", w.Code, rinfo)
	}
	w = do(s, "GET", "/api/rescue/info", "", map[string]string{"Authorization": "Bearer restore:" + rinfo.Token})
	var rinfo2 proto.RestoreInfo
	json.Unmarshal(w.Body.Bytes(), &rinfo2)
	if w.Code != 200 || rinfo2.Volume != "web01" {
		t.Fatalf("Rettungssystem: %d %s", w.Code, w.Body)
	}

	// a VM volume has no original location to restore to
	run(proto.JobRestoreFiles, proto.RestoreFilesParams{SnapshotID: snap1, Volume: "dc01", Overwrite: "always"}, false)

	// 4. one VM fails: the other is saved, the job is shown as failed
	host.Fail = "web01"
	snap3, msg := run(proto.JobBackup, proto.BackupParams{Kind: proto.KindVM}, false)
	if snap3 == "" {
		t.Fatalf("Teilerfolg ohne Backup: %s", msg)
	}
	sn3, _ := s.loadSnapshot(snap3)
	if len(sn3.Volumes) != 1 || sn3.Volumes[0].Key != "dc01" || len(sn3.Warnings) == 0 {
		t.Errorf("Teilerfolg: %+v, Warnungen %v", sn3.Volumes, sn3.Warnings)
	}
	if host.Pending() != 0 {
		t.Errorf("%d Checkpoints nicht entfernt", host.Pending())
	}

	// 5. unknown VM only
	run(proto.JobBackup, proto.BackupParams{Kind: proto.KindVM, Paths: []string{"gibtsnicht"}}, false)
}

func keys2(m map[string][]byte) []string {
	var out []string
	for k := range m {
		out = append(out, k)
	}
	return out
}
