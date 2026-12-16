package agent

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"runtime"
	"strings"
	"time"

	"bastion/internal/chunker"
	"bastion/internal/hyperv"
	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/proxmox"
	"bastion/internal/repo"
	"bastion/internal/transfer"
)

// Virtual disks are stored in fixed blocks at fixed offsets: a block that
// did not change gives the same chunk as last time and is not transferred
// again, and blocks reported as changed by the hypervisor can later be
// read alone and replace exactly their chunk.
const vmBlockSize = 1 << 20

// VMMeta is stored as vm.json in every VM volume.
type VMMeta struct {
	VM          hyperv.VM `json:"vm"`
	Host        string    `json:"host"`
	Consistency string    `json:"consistency"` // application | crash | offline
	Time        time.Time `json:"time"`
	// Files maps the disk paths of the VM to their file under disks/.
	Files map[string]string `json:"files"`
}

func (a *Agent) vmHost() hyperv.Host {
	if a.cfg.VMHost != nil {
		return a.cfg.VMHost
	}
	if h := hyperv.New(StateDir()); h != nil {
		return h
	}
	if h := proxmox.New(); h != nil {
		return h
	}
	return nil
}

// selectVMs keeps the VMs named in names (case-insensitive); none = all.
func selectVMs(vms []hyperv.VM, names []string) (sel []hyperv.VM, missing []string) {
	var want []string
	for _, n := range names {
		if n = strings.TrimSpace(n); n != "" {
			want = append(want, n)
		}
	}
	if len(want) == 0 {
		return vms, nil
	}
	for _, n := range want {
		found := false
		for _, vm := range vms {
			if strings.EqualFold(vm.Name, n) {
				sel = append(sel, vm)
				found = true
			}
		}
		if !found {
			missing = append(missing, n)
		}
	}
	return sel, missing
}

func (a *Agent) backupVMs(ctx context.Context, rep *reporter, p proto.BackupParams) proto.JobResult {
	host := a.vmHost()
	if host == nil {
		return proto.JobResult{Message: "Weder Hyper-V noch Proxmox VE ist auf diesem Rechner installiert"}
	}
	all, err := host.List(ctx)
	if err != nil {
		return proto.JobResult{Message: err.Error()}
	}
	vms, missing := selectVMs(all, p.Paths)
	hostname, _ := os.Hostname()
	snap := &repo.Snapshot{
		ID: newSnapshotID(), AgentID: a.cfg.AgentID, Hostname: hostname, OS: runtime.GOOS,
		PlanID: p.PlanID, Kind: proto.KindVM, Time: time.Now().UTC(), Parent: p.Parent,
	}
	if a.remote != nil {
		// a VMware host: not the machine of the proxy that reads it
		inf := a.remoteInfo()
		hostname, snap.Hostname, snap.OS, snap.OSVersion = a.remote.Name, a.remote.Name, "vmware", inf.OSVersion
	} else {
		snap.Machine, snap.OSVersion = machineNow()
	}
	for _, n := range missing {
		rep.Log("VM %s gibt es auf diesem Host nicht", n)
		snap.Warnings = append(snap.Warnings, fmt.Sprintf("VM %s nicht gefunden", n))
	}
	if len(vms) == 0 {
		return proto.JobResult{Message: "keine passende VM auf diesem Host gefunden"}
	}

	r := &backupRun{a: a, rep: rep}
	for _, vm := range vms {
		for _, d := range vm.Disks {
			r.total += d.Size
		}
	}
	r.up = transfer.NewUploader(ctx, a.c, transfer.NewLimiter(int64(p.BandwidthKBps)*1024))
	rep.Log("%d VM(s), %s virtuelle Festplatten", len(vms), layout.Human(r.total))

	var failed []string
	var fatal error
	for _, vm := range vms {
		vol, warns, err := r.vm(ctx, host, vm, hostname)
		snap.Warnings = append(snap.Warnings, warns...)
		if err != nil {
			if ctx.Err() != nil || r.up.Err() != nil {
				fatal = fmt.Errorf("%s: %w", vm.Name, err)
				break
			}
			rep.Log("VM %s nicht gesichert: %v", vm.Name, err)
			snap.Warnings = append(snap.Warnings, fmt.Sprintf("VM %s nicht gesichert: %v", vm.Name, err))
			failed = append(failed, vm.Name)
			continue
		}
		snap.Volumes = append(snap.Volumes, *vol)
	}
	if err := r.up.Close(); fatal == nil {
		fatal = err
	}
	if fatal == nil && ctx.Err() != nil {
		fatal = ctx.Err()
	}
	if fatal != nil {
		return proto.JobResult{Message: fatal.Error()}
	}
	if len(snap.Volumes) == 0 {
		return proto.JobResult{Message: "keine VM gesichert: " + strings.Join(failed, ", ")}
	}
	newBytes := r.up.NewBytes.Load()
	snap.Volumes[0].NewBytes = newBytes
	if _, err := a.c.JSON(ctx, "POST", "/api/agent/snapshots", snap, nil); err != nil {
		return proto.JobResult{Message: "Backup konnte nicht abgeschlossen werden: " + err.Error()}
	}
	msg := fmt.Sprintf("%d VM(s), %s gelesen, %s neu übertragen", len(snap.Volumes), layout.Human(r.bytes), layout.Human(newBytes))
	if len(failed) > 0 {
		// the backup of the other VMs is kept, but the job must show up as failed
		return proto.JobResult{Message: msg + "; nicht gesichert: " + strings.Join(failed, ", "), SnapshotID: snap.ID}
	}
	return proto.JobResult{Success: true, Message: msg, SnapshotID: snap.ID}
}

// vm backs up one VM into one volume.
func (r *backupRun) vm(ctx context.Context, host hyperv.Host, vm hyperv.VM, hostname string) (vol *repo.Volume, warns []string, err error) {
	// the sizes from List are only an estimate for the progress: from here
	// on the disks of this VM count with the size actually read
	for _, d := range vm.Disks {
		r.total -= d.Size
	}
	if sk, ok := host.(interface {
		SkippedDisks(context.Context, hyperv.VM) []string
	}); ok {
		if d := sk.SkippedDisks(ctx, vm); len(d) > 0 {
			r.rep.Log("VM %s: Platten mit backup=0 ausgelassen: %s", vm.Name, strings.Join(d, ", "))
			warns = append(warns, fmt.Sprintf("VM %s: Platten mit backup=0 nicht gesichert: %s", vm.Name, strings.Join(d, ", ")))
		}
	}
	r.rep.Log("VM %s (%s): erstelle Checkpoint", vm.Name, vm.State)
	cp, err := host.Checkpoint(ctx, vm, r.rep.Log)
	if err != nil {
		return nil, nil, fmt.Errorf("Checkpoint: %w", err)
	}
	defer func() {
		rctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Minute)
		defer cancel()
		if e := cp.Release(rctx); e != nil {
			r.rep.Log("VM %s: Checkpoint nicht entfernt: %v", vm.Name, e)
			warns = append(warns, fmt.Sprintf("VM %s: Checkpoint nicht entfernt (wird beim nächsten Backup entfernt): %v", vm.Name, e))
		}
	}()
	consistency := map[string]string{"application": "anwendungskonsistent", "crash": "absturzkonsistent", "offline": "ausgeschaltet"}[cp.Consistency()]
	r.rep.Log("VM %s: Checkpoint erstellt (%s)", vm.Name, consistency)
	if cp.Consistency() == "crash" {
		warns = append(warns, fmt.Sprintf("VM %s nur absturzkonsistent gesichert (Integrationsdienste prüfen)", vm.Name))
	}
	if vm.TPM {
		warns = append(warns, fmt.Sprintf("VM %s hat ein virtuelles TPM: dessen Schlüssel werden noch nicht gesichert (BitLocker-Wiederherstellungsschlüssel bereithalten)", vm.Name))
	}

	vol = &repo.Volume{Key: vm.Name, Root: vm.ID, FS: "hyperv", Snapshot: "hyperv-" + cp.Consistency()}
	now := time.Now().UnixNano()
	nodes := []*repo.Node{{Path: "", Type: repo.TypeDir, Mtime: now}, {Path: "disks", Type: repo.TypeDir, Mtime: now}}
	meta := VMMeta{VM: vm, Host: hostname, Consistency: cp.Consistency(), Time: time.Now().UTC(), Files: map[string]string{}}
	meta.VM.Disks = nil
	used := map[string]bool{}
	for _, d := range cp.Disks() {
		name := diskFileName(d, used)
		n, size, err := r.vmDisk(ctx, cp, d, "disks/"+name, now)
		if err != nil {
			return nil, warns, fmt.Errorf("%s: %w", d.Path, err)
		}
		d.Size = size
		meta.VM.Disks = append(meta.VM.Disks, d)
		meta.Files[d.Path] = name
		nodes = append(nodes, n)
		vol.Files++
		vol.Bytes += size
		vol.Size += size
	}
	vol.Used = vol.Size
	mb, _ := json.MarshalIndent(meta, "", "  ")
	nodes = append(nodes, &repo.Node{Path: "vm.json", Type: repo.TypeFile, Size: int64(len(mb)), StreamSize: int64(len(mb)), Mtime: now, Inline: mb})
	vol.Files++

	if vol.Tree, err = r.writeTree(nodes); err != nil {
		return nil, warns, err
	}
	r.rep.Log("VM %s: %d Festplatte(n), %s", vm.Name, len(meta.VM.Disks), layout.Human(vol.Size))
	return vol, warns, nil
}

// diskFileName names a disk after its controller slot and file, unique
// within the VM: "scsi0-1_daten.raw".
func diskFileName(d hyperv.Disk, used map[string]bool) string {
	base := path.Base(strings.ReplaceAll(d.Path, `\`, "/"))
	base = strings.TrimSuffix(base, path.Ext(base))
	// a frozen disk of a VM with own checkpoints is named like
	// "disk_8D2E…" (.avhdx); the slot keeps the name stable anyway
	name := fmt.Sprintf("%s%d-%d_%s", strings.ToLower(d.Controller), d.ControllerNumber, d.Location, base)
	name = strings.Map(func(c rune) rune {
		if strings.ContainsRune(`/\:*?"<>|`, c) {
			return '_'
		}
		return c
	}, name)
	out := name + ".raw"
	for i := 2; used[out]; i++ {
		out = fmt.Sprintf("%s-%d.raw", name, i)
	}
	used[out] = true
	return out
}

// vmDisk reads one virtual disk in fixed blocks.
func (r *backupRun) vmDisk(ctx context.Context, cp hyperv.Checkpoint, d hyperv.Disk, name string, mtime int64) (*repo.Node, int64, error) {
	dr, err := cp.Open(d)
	if err != nil {
		return nil, 0, err
	}
	defer dr.Close()
	size := dr.Size()
	r.total += size
	r.rep.Log("Lese %s (%s)", d.Path, layout.Human(size))
	n := &repo.Node{Path: name, Type: repo.TypeFile, Size: size, StreamSize: size, Mtime: mtime}
	buf := make([]byte, vmBlockSize)
	progress := func() {
		r.rep.Set(func(p *proto.Progress) {
			p.Bytes, p.Total = r.bytes, r.total
			p.Message = name
			if r.total > 0 {
				p.Percent = min(99, float64(r.bytes)*100/float64(r.total))
			}
		})
	}
	defer progress()
	last := time.Now()
	for off := int64(0); off < size; off += vmBlockSize {
		if err := ctx.Err(); err != nil {
			return nil, 0, err
		}
		b := buf[:min(vmBlockSize, size-off)]
		if k, err := dr.ReadAt(b, off); k < len(b) {
			if err == nil || errors.Is(err, io.EOF) {
				err = io.ErrUnexpectedEOF
			}
			return nil, 0, fmt.Errorf("Lesen bei %d: %w", off, err)
		}
		id, err := r.up.Add(b)
		if err != nil {
			return nil, 0, err
		}
		n.Chunks = append(n.Chunks, id)
		r.bytes += int64(len(b))
		if time.Since(last) > time.Second {
			last = time.Now()
			progress()
		}
	}
	return n, size, nil
}

// writeTree stores the nodes as a JSONL tree and returns its chunks.
func (r *backupRun) writeTree(nodes []*repo.Node) ([]repo.ID, error) {
	pr, pw := io.Pipe()
	go func() {
		tw := repo.NewTreeWriter(pw)
		for _, n := range nodes {
			if err := tw.Write(n); err != nil {
				pw.CloseWithError(err)
				return
			}
		}
		pw.CloseWithError(tw.Flush())
	}()
	var ids []repo.ID
	ch := chunker.New(pr)
	for {
		b, err := ch.Next()
		if err == io.EOF {
			return ids, nil
		}
		if err != nil {
			pr.CloseWithError(err)
			return nil, err
		}
		id, err := r.up.Add(b)
		if err != nil {
			pr.CloseWithError(err)
			return nil, err
		}
		ids = append(ids, id)
	}
}
