package proxmox

// Backup of the VMs of a Proxmox VE host (the other direction of this
// package): the agent on the host lists the VMs with qm and reads their
// disks block by block.
//
//   - A running VM gets a Proxmox snapshot without RAM ("bastion<time>").
//     If its QEMU guest agent is enabled and answers, Proxmox freezes the
//     file systems in the guest for the snapshot (Windows: VSS), so the
//     backup is application consistent, otherwise crash consistent. The
//     disks are read from the storage snapshot (LVM-Thin, ZFS). Storages
//     without such snapshots (qcow2 on dir/NFS) are refused for running VMs.
//   - A VM that is off is locked ("qm set --lock backup") so that it cannot
//     be started meanwhile, and its volumes are read directly.
//
// Release deletes the snapshot or removes the lock. Snapshots left over by
// an aborted backup are deleted before the next one.

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"

	"bastion/internal/hyperv"
)

const snapPrefix = "bastion"

var diskKey = regexp.MustCompile(`^(scsi|sata|ide|virtio)(\d+)$`)
var netKey = regexp.MustCompile(`^net(\d+)$`)

// config reads the current configuration of a VM ("key: value" lines, the
// snapshot sections are not part of qm config).
func (h *Host) config(ctx context.Context, id string) (map[string]string, error) {
	out, err := h.Run(ctx, "qm", "config", id)
	if err != nil {
		return nil, err
	}
	c := map[string]string{}
	sc := bufio.NewScanner(strings.NewReader(out))
	for sc.Scan() {
		k, v, ok := strings.Cut(sc.Text(), ": ")
		if ok {
			c[strings.TrimSpace(k)] = strings.TrimSpace(v)
		}
	}
	return c, nil
}

// opts splits "virtio=BC:24:11:F1:7B:2C,bridge=vmbr0,tag=5" or
// "local-lvm:vm-100-disk-0,discard=on,size=32G": first is the part before
// the first comma, the others are key=value.
func opts(v string) (first string, kv map[string]string, rest []string) {
	parts := strings.Split(v, ",")
	kv = map[string]string{}
	for _, p := range parts[1:] {
		k, val, _ := strings.Cut(p, "=")
		kv[k] = val
		if k != "size" {
			rest = append(rest, p)
		}
	}
	return parts[0], kv, rest
}

func parseSize(s string) int64 {
	if s == "" {
		return 0
	}
	mult := map[byte]int64{'K': 1 << 10, 'M': 1 << 20, 'G': 1 << 30, 'T': 1 << 40}
	m, ok := mult[s[len(s)-1]]
	if ok {
		s = s[:len(s)-1]
	} else {
		m = 1
	}
	f, err := strconv.ParseFloat(s, 64)
	if err != nil {
		return 0
	}
	return int64(f * float64(m))
}

// List returns the VMs of the host (templates are left out).
func (h *Host) List(ctx context.Context) ([]hyperv.VM, error) {
	out, err := h.Run(ctx, "qm", "list")
	if err != nil {
		return nil, err
	}
	var vms []hyperv.VM
	sc := bufio.NewScanner(strings.NewReader(out))
	for sc.Scan() {
		f := strings.Fields(sc.Text())
		// VMID NAME STATUS MEM(MB) BOOTDISK(GB) PID
		if len(f) < 3 || f[0] == "VMID" {
			continue
		}
		if _, err := strconv.Atoi(f[0]); err != nil {
			continue
		}
		c, err := h.config(ctx, f[0])
		if err != nil {
			continue // removed in the meantime
		}
		if c["template"] == "1" {
			continue
		}
		vms = append(vms, vmFromConfig(f[0], f[2], c))
	}
	sort.Slice(vms, func(i, j int) bool { return strings.ToLower(vms[i].Name) < strings.ToLower(vms[j].Name) })
	return vms, nil
}

func vmFromConfig(id, status string, c map[string]string) hyperv.VM {
	vm := hyperv.VM{Name: c["name"], Source: "proxmox", OSType: c["ostype"], SCSIHW: c["scsihw"], Machine: c["machine"], CPU: c["cpu"], Agent: c["agent"],
		State: map[string]string{"running": "Running", "stopped": "Off", "paused": "Paused"}[status], Generation: 1, Path: id}
	if vm.State == "" {
		vm.State = status
	}
	if vm.Name == "" {
		vm.Name = "VM" + id
	}
	// the SMBIOS UUID stays the same when the VM is renamed or migrated
	vm.ID = "pve-" + id
	if u := c["smbios1"]; u != "" {
		if _, kv, _ := opts("x," + u); kv["uuid"] != "" {
			vm.ID = kv["uuid"]
		}
	}
	cores, _ := strconv.Atoi(c["cores"])
	sockets, _ := strconv.Atoi(c["sockets"])
	vm.CPUs = max(1, cores) * max(1, sockets)
	mem, _ := strconv.ParseInt(c["memory"], 10, 64)
	if mem == 0 {
		mem = 512 // Proxmox default
	}
	vm.MemoryStartup = mem << 20
	if b, _ := strconv.ParseInt(c["balloon"], 10, 64); b > 0 && b < mem {
		vm.DynamicMemory, vm.MemoryMinimum, vm.MemoryMaximum = true, b<<20, mem<<20
	}
	if c["bios"] == "ovmf" {
		vm.Generation = 2
		if _, kv, _ := opts(c["efidisk0"]); kv["pre-enrolled-keys"] == "1" {
			vm.SecureBoot = true
			vm.SecureBootTemplate = "MicrosoftUEFICertificateAuthority"
			if hyperv.GuessOS(vm) == "windows" {
				vm.SecureBootTemplate = "MicrosoftWindows"
			}
		}
	}
	vm.TPM = c["tpmstate0"] != ""

	var nets []int
	for k := range c {
		if m := netKey.FindStringSubmatch(k); m != nil {
			n, _ := strconv.Atoi(m[1])
			nets = append(nets, n)
		}
	}
	sort.Ints(nets)
	for _, n := range nets {
		first, kv, _ := opts(c[fmt.Sprintf("net%d", n)])
		model, mac, _ := strings.Cut(first, "=")
		nic := hyperv.NIC{Name: fmt.Sprintf("net%d", n), Switch: kv["bridge"], Model: model,
			MAC: strings.ToUpper(strings.ReplaceAll(mac, ":", "")), StaticMAC: mac != ""}
		nic.VLAN, _ = strconv.Atoi(kv["tag"])
		vm.NICs = append(vm.NICs, nic)
	}

	// disks in boot order first, then by bus and number
	order := map[string]int{}
	if _, kv, _ := opts("x," + c["boot"]); kv["order"] != "" {
		for i, s := range strings.Split(kv["order"], ";") {
			order[s] = i + 1
		}
	}
	var slots []string
	for k := range c {
		if diskKey.MatchString(k) {
			slots = append(slots, k)
		}
	}
	sort.Slice(slots, func(i, j int) bool {
		oi, oj := order[slots[i]], order[slots[j]]
		if (oi == 0) != (oj == 0) {
			return oi != 0
		}
		if oi != oj {
			return oi < oj
		}
		return slotLess(slots[i], slots[j])
	})
	// all on one SCSI controller in this order, whatever the bus (Slot
	// keeps it): on Hyper-V generation 1 the boot disk then goes to IDE
	for _, s := range slots {
		vol, kv, rest := opts(c[s])
		if kv["media"] == "cdrom" || vol == "none" || !strings.Contains(vol, ":") || kv["backup"] == "0" {
			continue
		}
		vm.Disks = append(vm.Disks, hyperv.Disk{Path: vol, Slot: s, Options: strings.Join(rest, ","), Size: parseSize(kv["size"]),
			Controller: "SCSI", Location: len(vm.Disks)})
	}
	return vm
}

func slotLess(a, b string) bool {
	ma, mb := diskKey.FindStringSubmatch(a), diskKey.FindStringSubmatch(b)
	if ma[1] != mb[1] {
		return ma[1] < mb[1]
	}
	na, _ := strconv.Atoi(ma[2])
	nb, _ := strconv.Atoi(mb[2])
	return na < nb
}

// SkippedDisks names the disks excluded with backup=0 (for a warning).
func (h *Host) SkippedDisks(ctx context.Context, vm hyperv.VM) []string {
	c, err := h.config(ctx, vm.Path)
	if err != nil {
		return nil
	}
	var out []string
	for k, v := range c {
		if diskKey.MatchString(k) {
			if _, kv, _ := opts(v); kv["backup"] == "0" && kv["media"] != "cdrom" {
				out = append(out, k)
			}
		}
	}
	sort.Strings(out)
	return out
}

// storageTypeOf returns the type of a storage from pvesm status.
func (h *Host) storageTypeOf(ctx context.Context, name string) (string, error) {
	out, err := h.Run(ctx, "pvesm", "status")
	if err != nil {
		return "", err
	}
	sc := bufio.NewScanner(strings.NewReader(out))
	for sc.Scan() {
		f := strings.Fields(sc.Text())
		if len(f) >= 2 && f[0] == name {
			return f[1], nil
		}
	}
	return "", fmt.Errorf("Speicher %s nicht gefunden", name)
}

// Checkpoint freezes the disks of a VM, see the package comment above.
func (h *Host) Checkpoint(ctx context.Context, vm hyperv.VM, logf func(string, ...any)) (hyperv.Checkpoint, error) {
	id := vm.Path
	if id == "" {
		return nil, errors.New("VM-ID fehlt")
	}
	// current state and disks: the VM may have changed since List
	c, err := h.config(ctx, id)
	if err != nil {
		return nil, err
	}
	st, err := h.Run(ctx, "qm", "status", id)
	if err != nil {
		return nil, err
	}
	status := strings.TrimSpace(strings.TrimPrefix(strings.TrimSpace(st), "status:"))
	cur := vmFromConfig(id, status, c)
	if len(cur.Disks) == 0 {
		return nil, errors.New("die VM hat keine Platte, die gesichert werden kann")
	}
	h.removeOldSnapshots(ctx, id, logf)

	cp := &checkpoint{h: h, id: id, disks: cur.Disks, types: map[string]string{}}
	for _, d := range cur.Disks {
		storage, volname, _ := strings.Cut(d.Path, ":")
		t, err := h.storageTypeOf(ctx, storage)
		if err != nil {
			return nil, err
		}
		cp.types[d.Path] = t
		if strings.HasSuffix(volname, ".qcow2") || strings.HasSuffix(volname, ".vmdk") {
			return nil, fmt.Errorf("Platte %s ist %s: es werden nur Raw-Platten (LVM, LVM-Thin, ZFS, .raw) gesichert", d.Path, filepath.Ext(volname))
		}
	}

	if status != "running" && status != "paused" {
		if _, err := h.Run(ctx, "qm", "set", id, "--lock", "backup"); err != nil {
			return nil, fmt.Errorf("VM sperren: %w", err)
		}
		cp.locked, cp.consistency = true, "offline"
		return cp, nil
	}
	for p, t := range cp.types {
		if t != "lvmthin" && t != "zfspool" {
			return nil, fmt.Errorf("die VM läuft und Platte %s liegt auf %s (%s): ohne Speicher-Snapshot ist sie nicht konsistent lesbar. VM für das Backup ausschalten oder auf LVM-Thin/ZFS verschieben", p, strings.SplitN(p, ":", 2)[0], t)
		}
	}
	cp.consistency = "crash"
	if agentEnabled(c["agent"]) {
		if _, err := h.Run(ctx, "qm", "guest", "cmd", id, "ping"); err == nil {
			cp.consistency = "application"
		} else {
			logf("QEMU-Gast-Agent der VM %s antwortet nicht: Backup nur absturzkonsistent", vm.Name)
		}
	}
	cp.snap = fmt.Sprintf("%s%d", snapPrefix, time.Now().Unix())
	if _, err := h.Run(ctx, "qm", "snapshot", id, cp.snap, "--description", "Bastion Backup, wird nach dem Backup gelöscht"); err != nil {
		return nil, fmt.Errorf("Snapshot: %w", err)
	}
	return cp, nil
}

// agentEnabled reads the agent option: "1", "enabled=1,fstrim_cloned_disks=1", …
func agentEnabled(v string) bool {
	first, kv, _ := opts(v)
	return first == "1" || first == "enabled=1" || kv["enabled"] == "1"
}

// removeOldSnapshots deletes snapshots of an earlier, aborted backup.
func (h *Host) removeOldSnapshots(ctx context.Context, id string, logf func(string, ...any)) {
	out, err := h.Run(ctx, "qm", "listsnapshot", id)
	if err != nil {
		return
	}
	re := regexp.MustCompile(`\b(` + snapPrefix + `\d+)\b`)
	for _, m := range re.FindAllStringSubmatch(out, -1) {
		if _, err := h.Run(ctx, "qm", "delsnapshot", id, m[1]); err != nil {
			logf("alten Snapshot %s nicht gelöscht: %v", m[1], err)
		} else {
			logf("alten Snapshot %s eines abgebrochenen Backups gelöscht", m[1])
		}
	}
}

type checkpoint struct {
	h           *Host
	id          string
	disks       []hyperv.Disk
	types       map[string]string // disk path -> storage type
	snap        string
	locked      bool
	consistency string
	cleanup     []func(context.Context) // undo of Open (deactivate LVs, hide zvol snapshots)
	released    bool
}

func (c *checkpoint) Consistency() string  { return c.consistency }
func (c *checkpoint) Disks() []hyperv.Disk { return c.disks }

// Open opens the frozen content of a disk read-only.
func (c *checkpoint) Open(d hyperv.Disk) (hyperv.DiskReader, error) {
	ctx := context.Background()
	out, err := c.h.Run(ctx, "pvesm", "path", d.Path)
	if err != nil {
		return nil, err
	}
	p := strings.TrimSpace(out)
	if t := c.types[d.Path]; c.snap == "" && (t == "lvm" || t == "lvmthin") {
		// after a restart of the host the volumes of VMs that were not
		// started since then have no device node
		if _, err := c.h.Run(ctx, "lvchange", "-ay", "-Ky", filepath.Base(filepath.Dir(p))+"/"+filepath.Base(p)); err != nil {
			return nil, err
		}
	}
	if c.snap != "" {
		switch c.types[d.Path] {
		case "lvmthin":
			// LVM-Thin snapshot of /dev/<vg>/<lv>: <vg>/snap_<lv>_<snap>
			vg, lv := filepath.Base(filepath.Dir(p)), filepath.Base(p)
			snapLV := vg + "/snap_" + lv + "_" + c.snap
			if _, err := c.h.Run(ctx, "lvchange", "-ay", "-Ky", snapLV); err != nil {
				return nil, err
			}
			c.cleanup = append(c.cleanup, func(ctx context.Context) { c.h.Run(ctx, "lvchange", "-an", snapLV) })
			p = "/dev/" + snapLV
		case "zfspool":
			// /dev/zvol/<pool>/<vol>@<snap> exists only with snapdev=visible
			ds := strings.TrimPrefix(p, "/dev/zvol/")
			if _, err := c.h.Run(ctx, "zfs", "set", "snapdev=visible", ds); err != nil {
				return nil, err
			}
			c.cleanup = append(c.cleanup, func(ctx context.Context) { c.h.Run(ctx, "zfs", "inherit", "snapdev", ds) })
			p += "@" + c.snap
		}
	}
	var f *os.File
	for i := 0; ; i++ { // device nodes appear a moment later
		if f, err = c.h.OpenRead(p); err == nil || i == 50 {
			break
		}
		time.Sleep(200 * time.Millisecond)
	}
	if err != nil {
		return nil, fmt.Errorf("%s öffnen: %w", p, err)
	}
	size, err := f.Seek(0, io.SeekEnd)
	if err != nil {
		f.Close()
		return nil, err
	}
	return &reader{f: f, size: size}, nil
}

type reader struct {
	f    *os.File
	size int64
}

func (r *reader) ReadAt(p []byte, off int64) (int, error) { return r.f.ReadAt(p, off) }
func (r *reader) Close() error                            { return r.f.Close() }
func (r *reader) Size() int64                             { return r.size }

// Release deletes the snapshot or unlocks the VM.
func (c *checkpoint) Release(ctx context.Context) error {
	if c.released {
		return nil
	}
	for i := len(c.cleanup) - 1; i >= 0; i-- {
		c.cleanup[i](ctx)
	}
	c.cleanup = nil
	var err error
	if c.snap != "" {
		_, err = c.h.Run(ctx, "qm", "delsnapshot", c.id, c.snap)
	}
	if c.locked {
		if _, e := c.h.Run(ctx, "qm", "unlock", c.id); err == nil {
			err = e
		}
	}
	if err == nil {
		c.released = true
	}
	return err
}
