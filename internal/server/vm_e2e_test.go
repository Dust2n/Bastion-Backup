package server

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/json"
	"io"
	"log"
	"net/http/httptest"
	"path/filepath"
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
		AgentID: resp.AgentID, Secret: resp.Secret, SigningKey: resp.SigningKey, VMHost: host}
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

	run := func(typ string, params any, wantOK bool) (string, string) {
		t.Helper()
		id, err := s.enqueue(resp.AgentID, 0, typ, params, "test")
		if err != nil {
			t.Fatal(err)
		}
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
