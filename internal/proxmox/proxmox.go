// Package proxmox backs up the virtual machines of a Proxmox VE host
// (backup.go) and creates virtual machines from a VM backup on it. The
// Bastion agent runs on the Proxmox host itself and uses its command line
// tools (qm, pvesm, pvesh).
//
// A VM from Hyper-V gets hardware its guest can boot on without new
// drivers: Windows has no VirtIO drivers, so its disks go to SATA and its
// network cards are e1000; Linux gets VirtIO. Generation 2 VMs boot with
// OVMF (UEFI), with the Microsoft keys enrolled when Secure Boot was on.
package proxmox

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"

	"bastion/internal/hyperv"
)

// Runner runs a command and returns its standard output.
type Runner func(ctx context.Context, name string, args ...string) (string, error)

func execRunner(ctx context.Context, name string, args ...string) (string, error) {
	cmd := exec.CommandContext(ctx, name, args...)
	var out, errb bytes.Buffer
	cmd.Stdout, cmd.Stderr = &out, &errb
	if err := cmd.Run(); err != nil {
		msg := strings.TrimSpace(errb.String())
		if msg == "" {
			msg = err.Error()
		}
		return out.String(), fmt.Errorf("%s %s: %s", name, firstArg(args), msg)
	}
	return out.String(), nil
}

func firstArg(a []string) string {
	if len(a) == 0 {
		return ""
	}
	return a[0]
}

// Host is a Proxmox VE host.
type Host struct {
	Run Runner
	// Open opens the raw content of a new volume (tests replace it).
	Open func(path string) (*os.File, error)
	// OpenRead opens a volume or snapshot for backup (tests replace it).
	OpenRead func(path string) (*os.File, error)
	// SysNet is /sys/class/net (tests replace it).
	SysNet string
	// MemInfo is /proc/meminfo; empty = /proc/meminfo (tests replace it).
	MemInfo string
}

// New returns the local Proxmox VE host, or nil if this is none.
func New() *Host {
	if _, err := os.Stat("/usr/sbin/qm"); err != nil {
		return nil
	}
	if _, err := os.Stat("/etc/pve"); err != nil {
		return nil
	}
	return &Host{Run: execRunner, Open: func(p string) (*os.File, error) { return os.OpenFile(p, os.O_WRONLY, 0) },
		OpenRead: os.Open, SysNet: "/sys/class/net"}
}

// storage types whose volumes can be written as a local file or block
// device; zeroInit: a new volume reads as zeros
var storageTypes = map[string]struct{ file, zeroInit bool }{
	"lvmthin": {false, true},
	"zfspool": {false, true},
	"lvm":     {false, false},
	"dir":     {true, true},
	"nfs":     {true, true},
	"cifs":    {true, true},
	"btrfs":   {true, true},
}

func (h *Host) storages(ctx context.Context) ([]hyperv.Storage, error) {
	out, err := h.Run(ctx, "pvesm", "status", "--content", "images")
	if err != nil {
		return nil, err
	}
	var list []hyperv.Storage
	sc := bufio.NewScanner(strings.NewReader(out))
	for sc.Scan() {
		f := strings.Fields(sc.Text())
		// Name Type Status Total Used Available %
		if len(f) < 6 || f[0] == "Name" || f[2] != "active" {
			continue
		}
		if _, ok := storageTypes[f[1]]; !ok {
			continue
		}
		free, _ := strconv.ParseInt(f[5], 10, 64)
		list = append(list, hyperv.Storage{Name: f[0], Type: f[1], Free: free << 10})
	}
	return list, nil
}

func (h *Host) bridges() []string {
	var out []string
	entries, _ := os.ReadDir(h.SysNet)
	for _, e := range entries {
		if _, err := os.Stat(filepath.Join(h.SysNet, e.Name(), "bridge")); err == nil {
			out = append(out, e.Name())
		}
	}
	sort.Strings(out)
	return out
}

func (h *Host) Info(ctx context.Context) (hyperv.TargetInfo, error) {
	st, err := h.storages(ctx)
	if err != nil {
		return hyperv.TargetInfo{}, err
	}
	// an image becomes a VM through the rescue CD, which needs an ISO storage
	_, isoErr := h.isoStorage(ctx)
	return hyperv.TargetInfo{Kind: "proxmox", BootTest: true, ImageBootTest: isoErr == nil, Storages: st, Bridges: h.bridges(), ImageVM: isoErr == nil}, nil
}

var invalidName = regexp.MustCompile(`[^A-Za-z0-9.-]+`)

// vmName makes a valid Proxmox VM name (a DNS name) of name.
func vmName(name string) string {
	n := strings.Trim(invalidName.ReplaceAllString(name, "-"), "-.")
	if len(n) > 63 {
		n = strings.Trim(n[:63], "-.")
	}
	if n == "" {
		n = "restore"
	}
	return n
}

func (h *Host) Create(ctx context.Context, vm hyperv.VM, opt hyperv.RestoreOptions, logf func(string, ...any)) (hyperv.Build, error) {
	if strings.TrimSpace(opt.Name) == "" {
		return nil, errors.New("Name der VM fehlt")
	}
	sts, err := h.storages(ctx)
	if err != nil {
		return nil, err
	}
	var st *hyperv.Storage
	for i := range sts {
		if sts[i].Name == opt.Storage {
			st = &sts[i]
		}
	}
	if st == nil {
		return nil, fmt.Errorf("Speicher %q gibt es auf diesem Host nicht oder er nimmt keine VM-Platten auf", opt.Storage)
	}
	if opt.Network != "" {
		found := false
		for _, b := range h.bridges() {
			found = found || b == opt.Network
		}
		if !found {
			return nil, fmt.Errorf("Netzwerk-Bridge %s nicht gefunden", opt.Network)
		}
	}
	var need int64
	for _, d := range vm.Disks {
		need += d.Size
	}
	switch {
	case opt.TestOnly:
		// the test VM is removed again: on thin storage only its data counts
		space := hyperv.TestSpace(vm.Disks, storageTypes[st.Type].zeroInit)
		if err := h.testCapacity(vm.MemoryStartup, space, st.Free); err != nil {
			return nil, err
		}
	case opt.RecoverySwitch != "":
		// an image VM boots the rescue system during the restore
		if err := h.checkMemory(vmMemory(vm.MemoryStartup)); err != nil {
			return nil, err
		}
	case opt.Start:
		// the data is restored anyway, Finish leaves the VM off
		if err := h.checkMemory(vmMemory(vm.MemoryStartup)); err != nil && logf != nil {
			logf("Warnung: %v", err)
		}
	}
	if !storageTypes[st.Type].zeroInit && need > st.Free {
		return nil, fmt.Errorf("Auf %s sind nur %d GiB frei, die Platten brauchen %d GiB", st.Name, st.Free>>30, need>>30)
	}
	id := opt.VMID
	if id == 0 {
		out, err := h.Run(ctx, "pvesh", "get", "/cluster/nextid")
		if err != nil {
			return nil, err
		}
		if id, err = strconv.Atoi(strings.Trim(strings.TrimSpace(out), `"`)); err != nil {
			return nil, fmt.Errorf("nächste freie VM-ID nicht lesbar: %q", out)
		}
	} else if _, err := h.Run(ctx, "qm", "config", strconv.Itoa(id)); err == nil {
		return nil, fmt.Errorf("VM-ID %d ist schon vergeben", id)
	}
	guest := opt.OSType
	if guest != "windows" && guest != "linux" {
		guest = hyperv.GuessOS(vm)
	}
	b := &build{h: h, vm: vm, opt: opt, id: id, st: *st, os: guest, logf: logf, vols: map[string]string{}}
	if err := b.create(ctx); err != nil {
		if b.opt.TestOnly && b.created {
			cleanup, stop := context.WithTimeout(context.Background(), time.Minute)
			defer stop()
			if e := b.RemoveTest(cleanup); e != nil {
				return nil, fmt.Errorf("%w, Test-VM %d prüfen: %v", err, b.id, e)
			}
		} else {
			b.Abort(context.Background())
		}
		return nil, err
	}
	return b, nil
}

type build struct {
	h       *Host
	vm      hyperv.VM
	opt     hyperv.RestoreOptions
	id      int
	st      hyperv.Storage
	os      string
	logf    func(string, ...any)
	vols    map[string]string // original disk path -> slot (sata0, scsi1, …)
	slots   map[string]string // original disk path -> planned slot
	created bool
	isoPath string // rescue CD of an image VM
}

// native reports that the VM comes from Proxmox and keeps its hardware.
func (b *build) native() bool {
	return b.vm.Source == "proxmox" && (b.opt.OSType == "" || b.opt.OSType == hyperv.GuessOS(b.vm))
}

// diskOptions keeps the original options of a Proxmox disk (cache, ssd,
// iothread, …), without those bound to the old volume or the backup.
func (b *build) diskOptions(d hyperv.Disk) string {
	if b.opt.TestOnly || !b.native() || d.Slot == "" || b.slots[d.Path] != d.Slot {
		return ""
	}
	var keep []string
	for _, o := range strings.Split(d.Options, ",") {
		k, _, _ := strings.Cut(o, "=")
		if o != "" && k != "size" && k != "backup" && k != "replicate" && k != "import-from" {
			keep = append(keep, o)
		}
	}
	return strings.Join(keep, ",")
}

func (b *build) qm(ctx context.Context, args ...string) (string, error) {
	return b.h.Run(ctx, "qm", args...)
}

// create makes the empty VM: firmware, CPU, memory, network cards.
func (b *build) create(ctx context.Context) error {
	mem := vmMemory(b.vm.MemoryStartup) >> 20
	ostype := "l26"
	if b.os == "windows" {
		ostype = "win11"
		if b.vm.Generation != 2 {
			ostype = "win10"
		}
	}
	// a VM from Proxmox gets its own hardware back (its guest has the
	// drivers for it), unless the guest system was chosen differently
	same := b.native()
	desc := fmt.Sprintf("Aus einem Bastion-Backup wiederhergestellt: Hyper-V-VM %s (Generation %d).", b.vm.Name, max(1, b.vm.Generation))
	switch {
	case b.vm.Source == "proxmox":
		desc = fmt.Sprintf("Aus einem Bastion-Backup wiederhergestellt: Proxmox-VM %s (ID %s).", b.vm.Name, b.vm.Path)
	case b.opt.RecoverySwitch != "":
		desc = fmt.Sprintf("Aus einem Bastion-Systemabbild wiederhergestellt (%s).", map[bool]string{true: "UEFI", false: "BIOS"}[b.vm.Generation == 2])
	}
	if same && b.vm.OSType != "" {
		ostype = b.vm.OSType
	}
	args := []string{"create", strconv.Itoa(b.id), "--name", vmName(b.opt.Name), "--ostype", ostype,
		"--cores", strconv.Itoa(max(1, b.vm.CPUs)), "--memory", strconv.FormatInt(mem, 10),
		"--description", desc}
	if b.vm.DynamicMemory && same && b.vm.MemoryMinimum > 0 {
		args = append(args, "--balloon", strconv.FormatInt(b.vm.MemoryMinimum>>20, 10))
	}
	if same && b.vm.SCSIHW != "" {
		args = append(args, "--scsihw", b.vm.SCSIHW)
	} else if b.os == "linux" {
		args = append(args, "--scsihw", "virtio-scsi-single")
	}
	// qm create defaults to kvm64, on which Windows 11 24H2, Server 2025 and
	// their WinPE hang at boot (they need x86-64-v2); the web interface
	// suggests x86-64-v2-AES for new VMs
	cpu := "x86-64-v2-AES"
	if same && b.vm.CPU != "" {
		cpu = b.vm.CPU
	}
	args = append(args, "--cpu", cpu)
	if b.opt.TestOnly {
		args = append(args, "--agent", "enabled=1")
	} else if same && b.vm.Agent != "" {
		args = append(args, "--agent", b.vm.Agent)
	}
	if same && b.vm.Machine != "" && b.vm.Generation != 2 {
		args = append(args, "--machine", b.vm.Machine)
	}
	if b.vm.Generation == 2 {
		keys := "0"
		if b.vm.SecureBoot {
			keys = "1"
		}
		args = append(args, "--machine", "q35", "--bios", "ovmf",
			"--efidisk0", fmt.Sprintf("%s:1,efitype=4m,pre-enrolled-keys=%s", b.st.Name, keys))
		if b.vm.TPM {
			args = append(args, "--tpmstate0", b.st.Name+":1,version=v2.0")
			b.logf("Die VM hatte ein vTPM. Sein Schlüssel ist nicht im Backup, die neue VM bekommt ein neues: BitLocker im Gast fragt dann nach dem Wiederherstellungsschlüssel.")
		}
	}
	bridge, down := b.opt.Network, false
	if bridge == "" {
		if br := b.h.bridges(); len(br) > 0 {
			bridge, down = br[0], true
		}
	}
	model := "virtio"
	if b.os == "windows" {
		model = "e1000"
	}
	if bridge != "" {
		for i, n := range b.vm.NICs {
			v := model
			if same && n.Model != "" {
				v = n.Model
			}
			if b.opt.KeepMAC && len(n.MAC) == 12 {
				v += "=" + macColons(n.MAC)
			}
			v += ",bridge=" + bridge
			if n.VLAN > 0 {
				v += ",tag=" + strconv.Itoa(n.VLAN)
			}
			if down {
				v += ",link_down=1"
			}
			args = append(args, fmt.Sprintf("--net%d", i), v)
		}
	} else if len(b.vm.NICs) > 0 {
		b.logf("Keine Netzwerk-Bridge auf dem Host: die VM bekommt keine Netzwerkkarte")
	}
	// only after success: if qm create fails (e.g. the ID was taken in
	// the meantime), Abort must not destroy a VM that is not ours; qm
	// removes what it allocated itself
	if _, err := b.qm(ctx, args...); err != nil {
		return err
	}
	b.created = true
	// plan the slots: boot disk first
	b.slots = map[string]string{}
	bus, limit := "scsi", 30
	if b.os == "windows" {
		bus, limit = "sata", 6
	}
	if same {
		for _, d := range b.vm.Disks {
			if d.Slot == "" {
				same = false
			}
		}
	}
	if same {
		for _, d := range b.vm.Disks {
			b.slots[d.Path] = d.Slot
		}
		b.logf("VM %d (%s) auf Proxmox angelegt, Platten an den Original-Anschlüssen", b.id, vmName(b.opt.Name))
		return nil
	}
	for i, d := range hyperv.SortDisks(b.vm.Disks) {
		if i >= limit {
			return fmt.Errorf("%d Platten: am %s-Controller sind höchstens %d möglich", len(b.vm.Disks), strings.ToUpper(bus), limit)
		}
		b.slots[d.Path] = fmt.Sprintf("%s%d", bus, i)
	}
	b.logf("VM %d (%s) auf Proxmox angelegt, Platten an %s", b.id, vmName(b.opt.Name), strings.ToUpper(bus))
	return nil
}

func macColons(m string) string {
	var p []string
	for i := 0; i+2 <= len(m); i += 2 {
		p = append(p, m[i:i+2])
	}
	return strings.ToUpper(strings.Join(p, ":"))
}

var createdRE = regexp.MustCompile(`successfully created '([^']+)'`)

func (b *build) Disk(ctx context.Context, d hyperv.Disk, size int64) (hyperv.DiskWriter, error) {
	slot, ok := b.slots[d.Path]
	if !ok {
		return nil, fmt.Errorf("Platte %s steht nicht in den VM-Einstellungen des Backups", d.Path)
	}
	t := storageTypes[b.st.Type]
	name, err := b.alloc(ctx, size)
	if err != nil {
		return nil, err
	}
	opts := name
	if o := b.diskOptions(d); o != "" {
		opts += "," + o
	} else if b.os == "windows" || b.st.Type == "lvmthin" || b.st.Type == "zfspool" {
		opts += ",discard=on"
	}
	if _, err := b.qm(ctx, "set", strconv.Itoa(b.id), "--"+slot, opts); err != nil {
		return nil, err
	}
	b.vols[d.Path] = slot
	f, _, err := b.open(ctx, name)
	if err != nil {
		return nil, err
	}
	b.logf("Platte %s (%d GiB) als %s angelegt", name, size>>30, slot)
	return &disk{f: f, zero: t.zeroInit}, nil
}

// alloc creates a raw volume of size bytes for the VM on its storage.
func (b *build) alloc(ctx context.Context, size int64) (string, error) {
	kib := (size + 1023) >> 10
	t := storageTypes[b.st.Type]
	// a free volume name: vm-<id>-disk-<n>
	name := ""
	for n := 0; n < 100; n++ {
		cand := fmt.Sprintf("vm-%d-disk-%d", b.id, n)
		if t.file {
			cand += ".raw"
		}
		out, err := b.h.Run(ctx, "pvesm", "alloc", b.st.Name, strconv.Itoa(b.id), cand, strconv.FormatInt(kib, 10), "--format", "raw")
		if err == nil {
			if m := createdRE.FindStringSubmatch(out); m != nil {
				name = m[1]
			} else {
				name = b.st.Name + ":" + cand
				if t.file {
					name = fmt.Sprintf("%s:%d/%s", b.st.Name, b.id, cand)
				}
			}
			break
		}
		if !strings.Contains(err.Error(), "exist") {
			return "", err
		}
	}
	if name == "" {
		return "", errors.New("kein freier Name für die Platte gefunden")
	}
	return name, nil
}

// open opens the raw content of a volume for writing.
func (b *build) open(ctx context.Context, name string) (*os.File, string, error) {
	out, err := b.h.Run(ctx, "pvesm", "path", name)
	if err != nil {
		return nil, "", err
	}
	path := strings.TrimSpace(out)
	var f *os.File
	for i := 0; ; i++ { // a new zvol appears a moment later
		if f, err = b.h.Open(path); err == nil || i == 50 {
			break
		}
		time.Sleep(200 * time.Millisecond)
	}
	if err != nil {
		return nil, "", fmt.Errorf("Platte %s öffnen: %w", path, err)
	}
	return f, path, nil
}

type disk struct {
	f    *os.File
	zero bool
}

func (d *disk) WriteAt(p []byte, off int64) (int, error) { return d.f.WriteAt(p, off) }
func (d *disk) ZeroFilled() bool                         { return d.zero }
func (d *disk) Close() error {
	err := d.f.Sync()
	if e := d.f.Close(); err == nil {
		err = e
	}
	return err
}

func (b *build) Finish(ctx context.Context) (string, error) {
	if b.opt.RecoverySwitch != "" {
		if err := b.finishGuest(ctx); err != nil {
			return "", err
		}
	}
	boot := ""
	for _, d := range hyperv.SortDisks(b.vm.Disks) {
		if s, ok := b.vols[d.Path]; ok {
			boot = s
			break
		}
	}
	if boot == "" {
		return "", errors.New("keine Platte wiederhergestellt")
	}
	id := strconv.Itoa(b.id)
	if _, err := b.qm(ctx, "set", id, "--boot", "order="+boot); err != nil {
		return "", err
	}
	desc := fmt.Sprintf("VM %d (%s) auf Proxmox angelegt", b.id, vmName(b.opt.Name))
	if b.opt.Start {
		if err := b.h.checkMemory(vmMemory(b.vm.MemoryStartup)); err != nil {
			b.logf("VM %d bleibt aus: %v", b.id, err)
			return desc + ", aber nicht gestartet (zu wenig Arbeitsspeicher auf dem Host)", nil
		}
		if err := b.start(ctx); err != nil {
			return "", err
		}
		desc += " und gestartet"
	}
	return desc, nil
}

// Abort destroys the VM with all its volumes.
func (b *build) Abort(ctx context.Context) {
	if b.isoPath != "" {
		defer os.Remove(b.isoPath)
	}
	if !b.created {
		return
	}
	id := strconv.Itoa(b.id)
	b.qm(ctx, "stop", id)
	b.qm(ctx, "destroy", id, "--purge", "--destroy-unreferenced-disks", "1")
}
