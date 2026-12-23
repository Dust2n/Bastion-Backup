package proxmox

import (
	"bytes"
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"bastion/internal/hyperv"
)

// pveFake simulates a Proxmox host with two VMs and a template.
type pveFake struct {
	dir     string
	calls   []string
	status  map[string]string
	agentOK bool
}

const cfg101 = `agent: 1,fstrim_cloned_disks=1
balloon: 2048
bios: ovmf
boot: order=scsi1;ide2;net0
cores: 2
cpu: host
efidisk0: local-lvm:vm-101-disk-0,efitype=4m,pre-enrolled-keys=1,size=4M
ide2: local:iso/win.iso,media=cdrom,size=5G
machine: pc-q35-9.2
memory: 4096
name: win-srv
net0: virtio=BC:24:11:AA:BB:CC,bridge=vmbr0,tag=30
net1: e1000=BC:24:11:AA:BB:CD,bridge=vmbr1
ostype: win11
scsi0: local-lvm:vm-101-disk-2,discard=on,iothread=1,size=1M
scsi1: local-lvm:vm-101-disk-1,discard=on,iothread=1,size=2M,ssd=1
scsi2: local-lvm:vm-101-disk-3,backup=0,size=8M
scsihw: virtio-scsi-single
smbios1: uuid=7f1c2d3e-0000-4000-8000-000000000101
sockets: 1
tpmstate0: local-lvm:vm-101-disk-4,size=4M,version=v2.0
`

const cfg102 = `bios: seabios
boot: order=virtio0
cores: 1
memory: 1024
name: linux01
net0: virtio=BC:24:11:00:00:02,bridge=vmbr0
ostype: l26
virtio0: local:102/vm-102-disk-0.raw,size=1M
`

func (f *pveFake) run(ctx context.Context, name string, args ...string) (string, error) {
	c := name + " " + strings.Join(args, " ")
	f.calls = append(f.calls, c)
	switch {
	case c == "qm list":
		return "      VMID NAME                 STATUS     MEM(MB)    BOOTDISK(GB) PID\n" +
			"       101 win-srv              " + f.status["101"] + "    4096       2.00 1234\n" +
			"       102 linux01              " + f.status["102"] + "    1024       1.00 0\n" +
			"       900 tmpl                 stopped    1024       1.00 0\n", nil
	case c == "qm config 101":
		return cfg101, nil
	case c == "qm config 102":
		return cfg102, nil
	case c == "qm config 900":
		return "name: tmpl\ntemplate: 1\n", nil
	case strings.HasPrefix(c, "qm status "):
		return "status: " + f.status[args[1]] + "\n", nil
	case c == "qm listsnapshot 101":
		return "`-> bastion1700000000  2026-12-12 01:00:00  Bastion Backup\n    `-> current  You are here!\n", nil
	case strings.HasPrefix(c, "qm guest cmd"):
		if !f.agentOK {
			return "", errors.New("QEMU guest agent is not running")
		}
		return "", nil
	case c == "pvesm status":
		return "Name Type Status Total Used Available %\nlocal dir active 1 1 1 1%\nlocal-lvm lvmthin active 1 1 1 1%\n", nil
	case strings.HasPrefix(c, "pvesm path local-lvm:"):
		return "/dev/pve/" + strings.SplitN(args[1], ":", 2)[1] + "\n", nil
	case strings.HasPrefix(c, "pvesm path local:"):
		return filepath.Join(f.dir, "images", strings.SplitN(args[1], ":", 2)[1]) + "\n", nil
	}
	return "", nil
}

// open maps device paths to files in the temp folder.
func (f *pveFake) open(p string) (*os.File, error) {
	if strings.HasPrefix(p, "/dev/") {
		p = filepath.Join(f.dir, strings.ReplaceAll(strings.TrimPrefix(p, "/dev/"), "/", "_"))
	}
	return os.Open(p)
}

func newPVE(t *testing.T) (*pveFake, *Host) {
	f := &pveFake{dir: t.TempDir(), status: map[string]string{"101": "running", "102": "stopped"}}
	return f, &Host{Run: f.run, OpenRead: f.open, SysNet: t.TempDir(), MemInfo: memInfo(t, 64<<30)}
}

func (f *pveFake) has(t *testing.T, want string) {
	t.Helper()
	for _, c := range f.calls {
		if strings.Contains(c, want) {
			return
		}
	}
	t.Errorf("Aufruf %q fehlt:\n%s", want, strings.Join(f.calls, "\n"))
}

func TestListProxmox(t *testing.T) {
	_, h := newPVE(t)
	vms, err := h.List(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(vms) != 2 {
		t.Fatalf("%d VMs statt 2 (Vorlage muss fehlen): %+v", len(vms), vms)
	}
	l, w := vms[0], vms[1]
	if w.Name != "win-srv" || w.ID != "7f1c2d3e-0000-4000-8000-000000000101" || w.Path != "101" || w.State != "Running" {
		t.Errorf("VM 101: %+v", w)
	}
	if w.Generation != 2 || !w.SecureBoot || w.SecureBootTemplate != "MicrosoftWindows" || !w.TPM || w.CPUs != 2 ||
		w.MemoryStartup != 4<<30 || !w.DynamicMemory || w.MemoryMinimum != 2<<30 || w.Source != "proxmox" || w.OSType != "win11" {
		t.Errorf("Einstellungen VM 101: %+v", w)
	}
	if len(w.NICs) != 2 || w.NICs[0].Model != "virtio" || w.NICs[0].MAC != "BC2411AABBCC" || w.NICs[0].VLAN != 30 || w.NICs[1].Switch != "vmbr1" {
		t.Errorf("NICs: %+v", w.NICs)
	}
	// boot disk (scsi1) first, CD and backup=0 left out, EFI/TPM are no disks
	if len(w.Disks) != 2 || w.Disks[0].Slot != "scsi1" || w.Disks[0].Location != 0 || w.Disks[1].Slot != "scsi0" || w.Disks[1].Location != 1 {
		t.Errorf("Platten: %+v", w.Disks)
	}
	if w.Disks[0].Options != "discard=on,iothread=1,ssd=1" || w.Disks[0].Size != 2<<20 {
		t.Errorf("Optionen: %+v", w.Disks[0])
	}
	if hyperv.GuessOS(w) != "windows" || hyperv.GuessOS(l) != "linux" || l.Generation != 1 || l.State != "Off" {
		t.Errorf("linux01: %+v", l)
	}
	if got := h.SkippedDisks(context.Background(), w); len(got) != 1 || got[0] != "scsi2" {
		t.Errorf("ausgelassene Platten %v", got)
	}
}

func TestCheckpointRunningLVMThin(t *testing.T) {
	ctx := context.Background()
	f, h := newPVE(t)
	f.agentOK = true
	vms, _ := h.List(ctx)
	w := vms[1]
	cp, err := h.Checkpoint(ctx, w, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	if cp.Consistency() != "application" {
		t.Errorf("Konsistenz %s", cp.Consistency())
	}
	f.has(t, "qm delsnapshot 101 bastion1700000000") // left over from an aborted backup
	snap := cp.(*checkpoint).snap
	f.has(t, "qm snapshot 101 "+snap)
	// the snapshot LV is read, not the live volume
	content := bytes.Repeat([]byte{7}, 2<<20)
	os.WriteFile(filepath.Join(f.dir, "pve_snap_vm-101-disk-1_"+snap), content, 0o600)
	os.WriteFile(filepath.Join(f.dir, "pve_vm-101-disk-1"), make([]byte, 2<<20), 0o600)
	r, err := cp.Open(cp.Disks()[0])
	if err != nil {
		t.Fatal(err)
	}
	got := make([]byte, r.Size())
	r.ReadAt(got, 0)
	r.Close()
	if !bytes.Equal(got, content) || r.Size() != 2<<20 {
		t.Error("nicht aus dem Snapshot gelesen")
	}
	f.has(t, "lvchange -ay -Ky pve/snap_vm-101-disk-1_"+snap)
	if err := cp.Release(ctx); err != nil {
		t.Fatal(err)
	}
	f.has(t, "lvchange -an pve/snap_vm-101-disk-1_"+snap)
	f.has(t, "qm delsnapshot 101 "+snap)
	n := len(f.calls)
	cp.Release(ctx)
	if len(f.calls) != n {
		t.Error("zweites Release hat wieder etwas aufgerufen")
	}
}

func TestCheckpointCrashWithoutAgent(t *testing.T) {
	_, h := newPVE(t)
	vms, _ := h.List(context.Background())
	cp, err := h.Checkpoint(context.Background(), vms[1], t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	if cp.Consistency() != "crash" {
		t.Errorf("Konsistenz %s", cp.Consistency())
	}
}

// After a restart of the host the volumes of stopped VMs have no device node.
func TestStoppedVMActivatesVolume(t *testing.T) {
	ctx := context.Background()
	f, h := newPVE(t)
	vms, _ := h.List(ctx)
	h.OpenRead = func(string) (*os.File, error) { return os.Open(os.DevNull) }
	cp := &checkpoint{h: h, types: map[string]string{}}
	d := vms[1].Disks[0]
	cp.types[d.Path] = "lvmthin"
	r, err := cp.Open(d)
	if err != nil {
		t.Fatal(err)
	}
	r.Close()
	f.has(t, "lvchange -ay -Ky pve/vm-101-disk-1")
}

func TestCheckpointStoppedLocks(t *testing.T) {
	ctx := context.Background()
	f, h := newPVE(t)
	vms, _ := h.List(ctx)
	l := vms[0]
	cp, err := h.Checkpoint(ctx, l, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	if cp.Consistency() != "offline" {
		t.Errorf("Konsistenz %s", cp.Consistency())
	}
	f.has(t, "qm set 102 --lock backup")
	img := filepath.Join(f.dir, "images", "102")
	os.MkdirAll(img, 0o755)
	os.WriteFile(filepath.Join(img, "vm-102-disk-0.raw"), []byte("hallo"), 0o600)
	r, err := cp.Open(cp.Disks()[0])
	if err != nil {
		t.Fatal(err)
	}
	r.Close()
	cp.Release(ctx)
	f.has(t, "qm unlock 102")
	for _, c := range f.calls {
		if strings.HasPrefix(c, "qm snapshot") {
			t.Error("Snapshot für ausgeschaltete VM")
		}
	}
}

func TestCheckpointRunningOnDirRefused(t *testing.T) {
	f, h := newPVE(t)
	f.status["102"] = "running"
	vms, _ := h.List(context.Background())
	if _, err := h.Checkpoint(context.Background(), vms[0], t.Logf); err == nil || !strings.Contains(err.Error(), "ausschalten") {
		t.Errorf("laufende VM auf dir angenommen: %v", err)
	}
}

func TestRestoreProxmoxKeepsHardware(t *testing.T) {
	_, ph := newPVE(t)
	vms, _ := ph.List(context.Background())
	w := vms[1]
	f, h := newFake(t)
	b, err := h.Create(context.Background(), w, hyperv.RestoreOptions{Name: "win-copy", Storage: "local-lvm", Network: "vmbr1", VMID: 600}, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	for _, d := range w.Disks {
		wr, err := b.Disk(context.Background(), d, d.Size)
		if err != nil {
			t.Fatal(err)
		}
		wr.Close()
	}
	if _, err := b.Finish(context.Background()); err != nil {
		t.Fatal(err)
	}
	f.has(t, "--ostype win11")
	f.has(t, "--cpu host")
	f.has(t, "--scsihw virtio-scsi-single")
	f.has(t, "--balloon 2048")
	f.has(t, "--agent 1,fstrim_cloned_disks=1")
	f.has(t, "--net0 virtio,bridge=vmbr1,tag=30")
	f.has(t, "--net1 e1000,bridge=vmbr1")
	f.has(t, "--scsi1 local-lvm:vm-600-disk-0,discard=on,iothread=1,ssd=1")
	f.has(t, "--scsi0 local-lvm:vm-600-disk-1,discard=on,iothread=1")
	f.has(t, "--boot order=scsi1")
	f.has(t, "Proxmox-VM win-srv (ID 101)")
	f.hasNot(t, "sata")
}
