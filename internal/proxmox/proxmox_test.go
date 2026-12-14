package proxmox

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"bastion/internal/hyperv"
)

// fake simulates qm, pvesm and pvesh; volumes are files in a temp folder.
type fake struct {
	t       *testing.T
	dir     string
	calls   []string
	failOn  string // command prefix that fails
	created bool
	ticket  string // bastion-vm.json on the ticket disk when it was unmounted
	tasks   string // output of pvenode task list
	taskLog string // output of pvenode task log
}

func (f *fake) run(ctx context.Context, name string, args ...string) (string, error) {
	c := name + " " + strings.Join(args, " ")
	f.calls = append(f.calls, c)
	if f.failOn != "" && strings.HasPrefix(c, f.failOn) {
		return "", errors.New(c + ": fehlgeschlagen")
	}
	switch {
	case c == "pvesm status --content images":
		return "Name             Type     Status           Total            Used       Available        %\n" +
			"local-lvm     lvmthin     active       365760512       272820765        92939746   74.59%\n" +
			"ceph           rbd        active       100              1               99         1%\n" +
			"local-thick     lvm       active       10485760        0               10485760   0%\n", nil
	case c == "pvesh get /cluster/nextid":
		return "382\n", nil
	case strings.HasPrefix(c, "qm config "):
		return "", errors.New("VM existiert nicht")
	case strings.HasPrefix(c, "pvesm alloc "):
		vol := args[1] + ":" + args[3]
		size := 0
		fmt.Sscan(args[4], &size)
		p := filepath.Join(f.dir, args[3])
		if _, err := os.Stat(p); err == nil {
			return "", errors.New("volume already exists")
		}
		if err := os.WriteFile(p, nil, 0o600); err != nil {
			return "", err
		}
		os.Truncate(p, int64(size)<<10)
		return "successfully created '" + vol + "'\n", nil
	case c == "pvesm status --content iso":
		return "Name Type Status Total Used Available %\nlocal dir active 100 1 99 1%\n", nil
	case strings.HasPrefix(c, "qm status "):
		return "status: stopped\n", nil
	case name == "umount":
		b, _ := os.ReadFile(filepath.Join(args[0], "bastion-vm.json"))
		f.ticket = string(b)
		os.Remove(filepath.Join(args[0], "bastion-vm.json"))
	case strings.HasPrefix(c, "pvenode task list "):
		return f.tasks, nil
	case strings.HasPrefix(c, "pvenode task log "):
		return f.taskLog, nil
	case strings.HasPrefix(c, "pvesm path "):
		return filepath.Join(f.dir, strings.SplitN(args[1], ":", 2)[1]) + "\n", nil
	}
	return "", nil
}

func newFake(t *testing.T) (*fake, *Host) {
	f := &fake{t: t, dir: t.TempDir()}
	os.MkdirAll(filepath.Join(f.dir, "iso"), 0o755)
	net := t.TempDir()
	for _, n := range []string{"vmbr0", "vmbr1", "eno1"} {
		os.MkdirAll(filepath.Join(net, n), 0o755)
	}
	os.MkdirAll(filepath.Join(net, "vmbr0", "bridge"), 0o755)
	os.MkdirAll(filepath.Join(net, "vmbr1", "bridge"), 0o755)
	return f, &Host{Run: f.run, Open: func(p string) (*os.File, error) { return os.OpenFile(p, os.O_WRONLY, 0) }, SysNet: net,
		MemInfo: memInfo(t, 64<<30)}
}

// memInfo writes a /proc/meminfo with avail bytes available and no swap.
func memInfo(t *testing.T, avail int64) string {
	p := filepath.Join(t.TempDir(), "meminfo")
	s := fmt.Sprintf("MemTotal:       %d kB\nMemFree:        1024 kB\nMemAvailable:   %d kB\nSwapTotal:      0 kB\nSwapFree:       0 kB\n", (avail+(1<<30))>>10, avail>>10)
	if err := os.WriteFile(p, []byte(s), 0o600); err != nil {
		t.Fatal(err)
	}
	return p
}

func (f *fake) has(t *testing.T, want string) {
	t.Helper()
	for _, c := range f.calls {
		if strings.Contains(c, want) {
			return
		}
	}
	t.Errorf("Aufruf mit %q fehlt:\n%s", want, strings.Join(f.calls, "\n"))
}

func (f *fake) hasNot(t *testing.T, bad string) {
	t.Helper()
	for _, c := range f.calls {
		if strings.Contains(c, bad) {
			t.Errorf("unerwarteter Aufruf %q", c)
		}
	}
}

var guest = hyperv.VM{Name: "GUEST01", Generation: 2, CPUs: 2, MemoryStartup: 4 << 30, SecureBoot: true, SecureBootTemplate: "MicrosoftWindows",
	NICs: []hyperv.NIC{{Name: "LAN", MAC: "00155DB2EE00", VLAN: 20}},
	Disks: []hyperv.Disk{
		{Path: `E:\VMs\daten.vhdx`, Controller: "SCSI", Location: 1, Size: 2 << 20},
		{Path: `E:\VMs\GUEST01.vhdx`, Controller: "SCSI", Location: 0, Size: 3 << 20},
	}}

func TestInfo(t *testing.T) {
	_, h := newFake(t)
	ti, err := h.Info(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	// rbd cannot be written as a local device and is left out
	if ti.Kind != "proxmox" || len(ti.Storages) != 2 || ti.Storages[0].Name != "local-lvm" || ti.Storages[0].Free != 92939746<<10 ||
		strings.Join(ti.Bridges, ",") != "vmbr0,vmbr1" {
		t.Fatalf("%+v", ti)
	}
}

func TestRestoreWindows(t *testing.T) {
	f, h := newFake(t)
	ctx := context.Background()
	b, err := h.Create(ctx, guest, hyperv.RestoreOptions{Name: "GUEST01_restore", Storage: "local-lvm", Start: true}, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	// the data disk comes first in the backup, the boot disk is still sata0
	sys := bytes.Repeat([]byte{7}, 3<<20)
	for _, d := range []struct {
		disk hyperv.Disk
		data []byte
	}{{guest.Disks[0], bytes.Repeat([]byte{1}, 2<<20)}, {guest.Disks[1], sys}} {
		w, err := b.Disk(ctx, d.disk, int64(len(d.data)))
		if err != nil {
			t.Fatal(err)
		}
		if !w.ZeroFilled() {
			t.Error("lvmthin muss als genullt gelten")
		}
		w.WriteAt(d.data, 0)
		w.Close()
	}
	desc, err := b.Finish(ctx)
	if err != nil {
		t.Fatal(err)
	}
	f.has(t, "qm create 382 --name GUEST01-restore --ostype win11 --cores 2 --memory 4096")
	f.has(t, "--cpu x86-64-v2-AES")
	f.has(t, "--machine q35 --bios ovmf --efidisk0 local-lvm:1,efitype=4m,pre-enrolled-keys=1")
	f.has(t, "--net0 e1000,bridge=vmbr0,tag=20,link_down=1") // no network chosen: not connected, new MAC
	f.has(t, "qm set 382 --sata1 local-lvm:vm-382-disk-0,discard=on")
	f.has(t, "qm set 382 --sata0 local-lvm:vm-382-disk-1,discard=on")
	f.has(t, "qm set 382 --boot order=sata0")
	f.has(t, "qm start 382")
	f.hasNot(t, "virtio-scsi")
	f.hasNot(t, "destroy")
	if got, _ := os.ReadFile(filepath.Join(f.dir, "vm-382-disk-1")); !bytes.Equal(got, sys) {
		t.Error("Inhalt der Systemplatte weicht ab")
	}
	if !strings.Contains(desc, "382") {
		t.Errorf("Beschreibung %q", desc)
	}
}

func TestRestoreLinuxKeepMAC(t *testing.T) {
	f, h := newFake(t)
	vm := guest
	vm.SecureBootTemplate = "MicrosoftUEFICertificateAuthority"
	b, err := h.Create(context.Background(), vm, hyperv.RestoreOptions{Name: "web", Storage: "local-lvm", Network: "vmbr1", KeepMAC: true, VMID: 500}, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	w, err := b.Disk(context.Background(), vm.Disks[1], 1<<20)
	if err != nil {
		t.Fatal(err)
	}
	w.Close()
	if _, err := b.Finish(context.Background()); err != nil {
		t.Fatal(err)
	}
	f.has(t, "qm create 500 --name web --ostype l26")
	f.has(t, "--scsihw virtio-scsi-single")
	f.has(t, "--net0 virtio=00:15:5D:B2:EE:00,bridge=vmbr1,tag=20")
	f.has(t, "--scsi0 local-lvm:vm-500-disk-0")
	f.hasNot(t, "link_down")
	f.hasNot(t, "qm start")
}

func TestRestoreRefusesAndCleansUp(t *testing.T) {
	ctx := context.Background()
	_, h := newFake(t)
	if _, err := h.Create(ctx, guest, hyperv.RestoreOptions{Name: "x", Storage: "ceph"}, t.Logf); err == nil {
		t.Error("rbd-Speicher angenommen")
	}
	if _, err := h.Create(ctx, guest, hyperv.RestoreOptions{Name: "x", Storage: "local-lvm", Network: "eno1"}, t.Logf); err == nil {
		t.Error("Netzwerkkarte ohne Bridge als Bridge angenommen")
	}
	// thick LVM: the disks must fit (5 MiB do, 10 GiB do not)
	big := guest
	big.Disks = []hyperv.Disk{{Path: "a", Controller: "SCSI", Size: 20 << 30}}
	if _, err := h.Create(ctx, big, hyperv.RestoreOptions{Name: "x", Storage: "local-thick"}, t.Logf); err == nil || !strings.Contains(err.Error(), "frei") {
		t.Errorf("zu große Platten auf thick LVM: %v", err)
	}

	// qm create fails (ID taken in the meantime): nothing is destroyed
	f, h := newFake(t)
	f.failOn = "qm create"
	if _, err := h.Create(ctx, guest, hyperv.RestoreOptions{Name: "x", Storage: "local-lvm"}, t.Logf); err == nil {
		t.Fatal("Fehler von qm create verschluckt")
	}
	f.hasNot(t, "destroy")

	// failure later: the VM with its volumes is removed
	f, h = newFake(t)
	f.failOn = "qm set 382 --boot"
	b, err := h.Create(ctx, guest, hyperv.RestoreOptions{Name: "x", Storage: "local-lvm"}, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	w, _ := b.Disk(ctx, guest.Disks[1], 1<<20)
	w.Close()
	if _, err := b.Finish(ctx); err == nil {
		t.Fatal("Fehler beim Abschluss verschluckt")
	}
	b.Abort(ctx)
	f.has(t, "qm destroy 382 --purge --destroy-unreferenced-disks 1")
}

func TestVMName(t *testing.T) {
	for in, want := range map[string]string{"GUEST01-restore": "GUEST01-restore", "Mein Server (alt)": "Mein-Server-alt", "__": "restore", "a_b.c": "a-b.c"} {
		if got := vmName(in); got != want {
			t.Errorf("vmName(%q) = %q, erwartet %q", in, got, want)
		}
	}
}

func TestImageVMRescue(t *testing.T) {
	f, h := newFake(t)
	if ti, _ := h.Info(context.Background()); !ti.ImageVM {
		t.Fatal("Image-VM nicht angeboten")
	}
	// as the agent builds it for a UEFI Windows image
	vm := hyperv.VM{Name: "SRV01-restore", Generation: 2, CPUs: 4, MemoryStartup: 8 << 30, SecureBoot: true,
		Disks: []hyperv.Disk{{Path: "Disk-00.vhdx", Controller: "SCSI", Size: 4 << 20}, {Path: "Disk-01.vhdx", Controller: "SCSI", Location: 1, Size: 8 << 20}}}
	opt := hyperv.RestoreOptions{Name: "SRV01-restore", Storage: "local-thick", RecoverySwitch: "vmbr1", Network: "vmbr0", OSType: "windows", CPUs: 4, MemoryMiB: 8192}
	b, err := h.Create(context.Background(), vm, opt, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	if err := b.(*build).BootRescue(context.Background(), strings.NewReader("ISO"), []byte(`{"image_vm":true}`)); err != nil {
		t.Fatal(err)
	}
	f.has(t, "qm set 382 --sata0 local-thick:vm-382-disk-0,discard=on")
	f.has(t, "qm set 382 --sata1 local-thick:vm-382-disk-1")
	f.has(t, "pvesm alloc local-thick 382 vm-382-disk-2 131072")
	f.has(t, "qm set 382 --ide3 local-thick:vm-382-disk-2")
	f.has(t, "mkfs.vfat -F 32 -n BASTION --offset 2048 "+filepath.Join(f.dir, "vm-382-disk-2")+" 130048")
	f.has(t, "qm set 382 --net0 e1000,bridge=vmbr1 --ide2 local:iso/bastion-rescue-vm382.iso,media=cdrom --boot order=ide2")
	f.has(t, "qm start 382")
	f.has(t, "pre-enrolled-keys=1")
	f.has(t, "Bastion-Systemabbild wiederhergestellt (UEFI)")
	if f.ticket != `{"image_vm":true}` {
		t.Fatalf("Ticket %q", f.ticket)
	}
	raw, _ := os.ReadFile(filepath.Join(f.dir, "vm-382-disk-2"))
	if len(raw) != 128<<20 || raw[510] != 0x55 || raw[511] != 0xAA || raw[446+4] != 0x0C {
		t.Fatal("Partitionstabelle der Ticketplatte fehlt")
	}
	iso := filepath.Join(f.dir, "iso", "bastion-rescue-vm382.iso")
	if b, _ := os.ReadFile(iso); string(b) != "ISO" {
		t.Fatal("ISO nicht abgelegt")
	}
	desc, err := b.Finish(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	f.has(t, "qm set 382 --delete ide2,net0")
	f.has(t, "qm disk unlink 382 --idlist ide3 --force 1")
	f.has(t, "qm set 382 --net0 e1000,bridge=vmbr0")
	f.has(t, "qm set 382 --boot order=sata0")
	if _, err := os.Stat(iso); !os.IsNotExist(err) {
		t.Fatal("ISO nicht entfernt")
	}
	t.Log(desc)
}

func TestBootProbeSafety(t *testing.T) {
	f, h := newFake(t)
	cfg := "name: btest-abc\nnet0: virtio,bridge=vmbr0"
	h.Run = func(ctx context.Context, cmd string, args ...string) (string, error) {
		if cmd == "qm" && args[0] == "config" {
			return cfg, nil
		}
		return f.run(ctx, cmd, args...)
	}
	ctx := context.Background()
	b := &build{h: h, logf: t.Logf, created: true, id: 382, opt: hyperv.RestoreOptions{Name: "btest-abc", TestOnly: true}}
	if b.CheckBoot(ctx) == nil {
		t.Fatal("accepted network adapter")
	}
	cfg = "name: other"
	if b.RemoveTest(ctx) == nil || len(f.calls) > 0 {
		t.Fatal(f.calls)
	}
	cfg = "name: btest-abc"
	if err := b.CheckBoot(ctx); err != nil {
		t.Fatal(err)
	}
	if err := b.RemoveTest(ctx); err != nil {
		t.Fatal(err)
	}
	f.has(t, "qm guest cmd 382 ping")
	f.has(t, "qm destroy 382")
	if b.RemoveTest(ctx) == nil {
		t.Fatal("removed twice")
	}
}

func TestImageVMNeedsMemory(t *testing.T) {
	// as on a nested Proxmox with 8 GB: 6 GiB free, the image VM wants 8 GiB
	f, h := newFake(t)
	h.MemInfo = memInfo(t, 6<<30)
	vm := hyperv.VM{Name: "W01-restore", Generation: 2, CPUs: 4, MemoryStartup: 8 << 30,
		Disks: []hyperv.Disk{{Path: "Disk-00.vhdx", Controller: "SCSI", Size: 4 << 20}}}
	opt := hyperv.RestoreOptions{Name: "W01-restore", Storage: "local-lvm", RecoverySwitch: "vmbr1", OSType: "windows", CPUs: 4, MemoryMiB: 8192}
	_, err := h.Create(context.Background(), vm, opt, t.Logf)
	if err == nil || !strings.Contains(err.Error(), "zu wenig Arbeitsspeicher") || !strings.Contains(err.Error(), "höchstens 5 GiB") {
		t.Fatalf("Fehler %v", err)
	}
	f.hasNot(t, "qm create")

	// 4 GiB fit
	vm.MemoryStartup = 4 << 30
	if _, err := h.Create(context.Background(), vm, opt, t.Logf); err != nil {
		t.Fatal(err)
	}
	f.has(t, "--memory 4096")
}

func TestRestoreStartWithoutMemoryLeavesVMOff(t *testing.T) {
	ctx := context.Background()
	f, h := newFake(t)
	h.MemInfo = memInfo(t, 2<<30)
	b, err := h.Create(ctx, guest, hyperv.RestoreOptions{Name: "x", Storage: "local-lvm", Start: true}, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	w, _ := b.Disk(ctx, guest.Disks[1], 1<<20)
	w.Close()
	desc, err := b.Finish(ctx)
	if err != nil || !strings.Contains(desc, "nicht gestartet") {
		t.Fatalf("%q, %v", desc, err)
	}
	f.hasNot(t, "qm start")
}

func TestStartErrorHasTaskLog(t *testing.T) {
	f, h := newFake(t)
	f.failOn = "qm start"
	f.tasks = fmt.Sprintf(`[{"upid":"UPID:pve:00000C3D:0000AE5C:6B201F5F:qmstart:382:root@pam:","status":"start failed: QEMU exited with code 1","starttime":%d,"type":"qmstart","id":"382"}]`, time.Now().Unix())
	f.taskLog = "kvm: cannot set up guest memory 'pc.ram': Cannot allocate memory\n\nTASK ERROR: start failed: QEMU exited with code 1\n"
	vm := hyperv.VM{Name: "W01-restore", Generation: 2, CPUs: 2, MemoryStartup: 2 << 30,
		Disks: []hyperv.Disk{{Path: "Disk-00.vhdx", Controller: "SCSI", Size: 4 << 20}}}
	opt := hyperv.RestoreOptions{Name: "W01-restore", Storage: "local-lvm", RecoverySwitch: "vmbr1", OSType: "windows", CPUs: 2, MemoryMiB: 2048}
	b, err := h.Create(context.Background(), vm, opt, t.Logf)
	if err != nil {
		t.Fatal(err)
	}
	err = b.(*build).BootRescue(context.Background(), strings.NewReader("ISO"), []byte(`{}`))
	if err == nil || !strings.Contains(err.Error(), "Proxmox-Tasklog: kvm: cannot set up guest memory 'pc.ram': Cannot allocate memory") ||
		strings.Contains(err.Error(), "TASK ERROR") {
		t.Fatalf("Fehler %v", err)
	}
	f.has(t, "pvenode task list --vmid 382 --typefilter qmstart --limit 1 --output-format json")

	// an older failed start does not explain this one
	f.calls = nil
	f.tasks = `[{"upid":"UPID:pve:1:2:3:qmstart:382:root@pam:","status":"start failed","starttime":1000}]`
	err = b.(*build).start(context.Background())
	if err == nil || strings.Contains(err.Error(), "Tasklog") {
		t.Fatalf("Fehler %v", err)
	}
	f.hasNot(t, "pvenode task log")
}

func TestTaskLogReason(t *testing.T) {
	for log, want := range map[string]string{
		"a\nb\nc\nd\nTASK ERROR: x\n": "b; c; d",
		"TASK ERROR: nur das\n":       "",
		"TASK OK\n":                   "",
	} {
		if got := taskLogReason(log); got != want {
			t.Errorf("taskLogReason(%q) = %q, erwartet %q", log, got, want)
		}
	}
	if got := taskLogReason(strings.Repeat("ä", 500)); len([]rune(got)) != 402 {
		t.Errorf("nicht gekürzt: %d Zeichen", len([]rune(got)))
	}
}

func TestTestVMSpaceOnThinStorage(t *testing.T) {
	// a 200 GiB disk with 20 GiB of data: fits the 88 GiB of local-lvm (thin),
	// not the 10 GiB of local-thick; without a data estimate the full size counts
	ctx := context.Background()
	vm := hyperv.VM{Name: "btest-x", Generation: 2, CPUs: 2, MemoryStartup: 2 << 30,
		Disks: []hyperv.Disk{{Path: "Disk-00.vhdx", Controller: "SCSI", Size: 200 << 30, Data: 20 << 30}}}
	_, h := newFake(t)
	if _, err := h.Create(ctx, vm, hyperv.RestoreOptions{Name: "btest-x", Storage: "local-lvm", TestOnly: true}, t.Logf); err != nil {
		t.Fatalf("Thin-Speicher: %v", err)
	}
	_, h = newFake(t)
	vm.Disks[0].Data = 0
	if _, err := h.Create(ctx, vm, hyperv.RestoreOptions{Name: "btest-x", Storage: "local-lvm", TestOnly: true}, t.Logf); err == nil || !strings.Contains(err.Error(), "nicht genug Platz") {
		t.Fatalf("ohne Datenmenge: %v", err)
	}
	_, h = newFake(t)
	vm.Disks[0].Size, vm.Disks[0].Data = 12<<30, 1<<30
	if _, err := h.Create(ctx, vm, hyperv.RestoreOptions{Name: "btest-x", Storage: "local-thick", TestOnly: true}, t.Logf); err == nil {
		t.Fatal("Thick-LVM mit voller Größe angenommen")
	}
}
