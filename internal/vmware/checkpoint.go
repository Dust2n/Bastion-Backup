package vmware

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/vmware/govmomi/object"
	"github.com/vmware/govmomi/vim25/methods"
	"github.com/vmware/govmomi/vim25/mo"
	"github.com/vmware/govmomi/vim25/progress"
	"github.com/vmware/govmomi/vim25/soap"
	"github.com/vmware/govmomi/vim25/types"

	"bastion/internal/hyperv"
)

// snapPrefix names the snapshots of Bastion; ones left over by an aborted
// backup are deleted before the next one.
const snapPrefix = "bastion-"

type checkpoint struct {
	s           *session_
	vm          *object.VirtualMachine
	snap        *types.ManagedObjectReference
	disks       []hyperv.Disk
	files       map[string]diskFile // by hyperv.Disk.Path
	consistency string
	logf        func(string, ...any)

	ex *exportState // reading over a helper VM

	mu       sync.Mutex
	open     io.Closer
	released bool
}

// diskFile is a disk of the snapshot and its temporary copy.
type diskFile struct {
	ds    *object.Datastore
	src   string // "[ds] vm/vm.vmdk", frozen by the snapshot
	copy  string // "[ds] bastion-tmp/….vmdk"
	key   int32
	size  int64
	cbt   bool
	areas []extent // in use; nil = unknown
}

// tmpDir holds the temporary copies of the disks on each datastore.
const tmpDir = "bastion-tmp"

// Checkpoint takes a snapshot of the VM. From then on the VM writes into
// delta files, and its base disks do not change until Release.
func (h *Host) Checkpoint(ctx context.Context, vm hyperv.VM, logf func(string, ...any)) (hyperv.Checkpoint, error) {
	s, err := h.login(ctx)
	if err != nil {
		return nil, err
	}
	cp := &checkpoint{s: s, logf: logf, files: map[string]diskFile{}}
	ok := false
	defer func() {
		if !ok {
			cp.Release(context.WithoutCancel(ctx))
		}
	}()
	m, err := s.find(ctx, vm)
	if err != nil {
		return nil, err
	}
	cp.vm = object.NewVirtualMachine(s.c, m.Reference())
	cp.removeOldHelpers(ctx, vm) // they use the disks of old snapshots
	if cp.removeOld(ctx, m, logf) {
		if m, err = s.find(ctx, vm); err != nil {
			return nil, err
		}
	}
	if m.Snapshot != nil && len(m.Snapshot.RootSnapshotList) > 0 {
		var names []string
		var walk func([]types.VirtualMachineSnapshotTree)
		walk = func(l []types.VirtualMachineSnapshotTree) {
			for _, t := range l {
				names = append(names, t.Name)
				walk(t.ChildSnapshotList)
			}
		}
		walk(m.Snapshot.RootSnapshotList)
		return nil, fmt.Errorf("die VM hat eigene Snapshots (%s): vor der Sicherung löschen, damit Bastion die Platten lesen kann", strings.Join(names, ", "))
	}
	// Changed Block Tracking tells which areas of a thin disk are in use,
	// so that only those are read; it takes effect with the next snapshot
	if m.Config.ChangeTrackingEnabled == nil || !*m.Config.ChangeTrackingEnabled {
		if err := cp.enableCBT(ctx); err != nil {
			logf("VM %s: Changed Block Tracking nicht eingeschaltet (%v), die Platten werden ganz gelesen", vm.Name, err)
		} else {
			logf("VM %s: Changed Block Tracking eingeschaltet (liest künftig nur belegte Bereiche)", vm.Name)
		}
	}

	name := snapPrefix + time.Now().Format("20060102-150405")
	running := m.Runtime.PowerState == types.VirtualMachinePowerStatePoweredOn
	cp.consistency = "offline"
	if running {
		cp.consistency = "crash"
		if m.Guest != nil && m.Guest.ToolsRunningStatus == string(types.VirtualMachineToolsRunningStatusGuestToolsRunning) {
			ref, err := cp.snapshot(ctx, name, true)
			if err == nil {
				cp.snap, cp.consistency = ref, "application"
			} else {
				logf("VM %s: Snapshot mit Stilllegung im Gast fehlgeschlagen (%v), versuche ohne", vm.Name, err)
			}
		} else {
			logf("VM %s: VMware Tools laufen nicht, der Snapshot ist nur absturzkonsistent", vm.Name)
		}
	}
	if cp.snap == nil {
		if cp.snap, err = cp.snapshot(ctx, name, false); err != nil {
			return nil, fmt.Errorf("Snapshot: %w", err)
		}
	}

	// the disks as they were at the snapshot
	var sm mo.VirtualMachineSnapshot
	if err := cp.vm.Properties(ctx, *cp.snap, []string{"config"}, &sm); err != nil {
		return nil, fmt.Errorf("Snapshot lesen: %w", err)
	}
	snapVM, _ := vmFromConfig(m.Name, &sm.Config, m.Runtime.PowerState)
	cp.disks = snapVM.Disks
	if len(cp.disks) == 0 {
		return nil, errors.New("die VM hat keine sicherbare Festplatte")
	}
	for _, d := range sm.Config.Hardware.Device {
		vd, ok := d.(*types.VirtualDisk)
		if !ok {
			continue
		}
		fb, ok := vd.Backing.(*types.VirtualDiskFlatVer2BackingInfo)
		if !ok || fb.Datastore == nil {
			continue
		}
		var p object.DatastorePath
		if !p.FromString(fb.FileName) || !strings.HasSuffix(p.Path, ".vmdk") {
			continue
		}
		ds := object.NewDatastore(s.c, *fb.Datastore)
		if err := ds.FindInventoryPath(ctx); err != nil {
			return nil, fmt.Errorf("Datastore von %s: %w", fb.FileName, err)
		}
		size := vd.CapacityInBytes
		if size == 0 {
			size = vd.CapacityInKB * 1024
		}
		cp.files[fb.FileName] = diskFile{ds: ds, src: fb.FileName, key: vd.Key, size: size, cbt: fb.ChangeId != ""}
	}
	for _, d := range cp.disks {
		if _, ok := cp.files[d.Path]; !ok {
			return nil, fmt.Errorf("Platte %s: Art nicht unterstützt (nur VMFS-/NFS-Platten ohne eigene Snapshots)", d.Path)
		}
	}

	// a running VM: read over a helper VM (see export.go); the snapshot
	// stays until Release
	cp.cleanTmp(ctx, vm)
	if running {
		err := cp.export(ctx, vm)
		if err == nil {
			logf("VM %s: lese die Platten über die Hilfs-VM %s (ohne Kopie)", vm.Name, helperName(vm))
			ok = true
			return cp, nil
		}
		logf("VM %s: Lesen über eine Hilfs-VM nicht möglich (%v), kopiere die Platten stattdessen", vm.Name, err)
		if e := cp.releaseExport(context.WithoutCancel(ctx)); e != nil {
			logf("VM %s: %v", vm.Name, e)
		}
	}
	// otherwise ESXi copies the disks like vmkfstools -i: each disk is
	// copied thin next to the original, the snapshot is deleted right
	// after (the VM runs without delta files again) and the copies are read
	stamp := time.Now().Format("20060102-150405")
	// a VM that is off holds no lock on its disks: they are read directly,
	// the snapshot only keeps them unchanged should it be started meanwhile
	direct := !running
	for _, d := range cp.disks {
		if deltaDisk.MatchString(d.Path) {
			direct = false
		}
	}
	for i, d := range cp.disks {
		f := cp.files[d.Path]
		f.areas = cp.usedAreas(ctx, f)
		used := f.size
		if f.areas != nil {
			used = 0
			for _, a := range f.areas {
				used += a.length
			}
		}
		if direct {
			cp.files[d.Path] = f
			logf("VM %s ist aus: lese %s direkt (%d MiB belegt)", vm.Name, d.Path, used>>20)
			continue
		}
		if err := cp.checkSpace(ctx, f.ds, used); err != nil {
			return nil, err
		}
		f.copy = f.ds.Path(fmt.Sprintf("%s/%s%s-%s-%d.vmdk", tmpDir, snapPrefix, tmpTag(vm), stamp, i))
		cp.files[d.Path] = f
		logf("VM %s: kopiere %s (%d MiB belegt) für das Lesen", vm.Name, d.Path, used>>20)
		if err := cp.copyDisk(ctx, f); err != nil {
			return nil, fmt.Errorf("Platte %s kopieren: %w", d.Path, err)
		}
	}
	if !direct {
		if err := removeSnapshot(ctx, cp.s, *cp.snap); err != nil {
			logf("VM %s: Snapshot nicht gelöscht (%v), wird beim nächsten Backup entfernt", vm.Name, err)
		} else {
			cp.snap = nil
		}
	}
	ok = true
	return cp, nil
}

// deltaDisk matches the delta files of snapshots ("vm-000001.vmdk").
var deltaDisk = regexp.MustCompile(`-\d{6}\.vmdk$`)

// tmpTag identifies the temporary copies of a VM.
func tmpTag(vm hyperv.VM) string {
	id := strings.ReplaceAll(vm.ID, "-", "")
	if len(id) > 12 {
		id = id[:12]
	}
	return id
}

func (cp *checkpoint) copyDisk(ctx context.Context, f diskFile) error {
	dc, err := cp.datacenter(ctx)
	if err != nil {
		return err
	}
	fm := f.ds.NewFileManager(dc, false)
	fm.FileManager.MakeDirectory(ctx, f.ds.Path(tmpDir), dc, true)
	vdm := object.NewVirtualDiskManager(cp.s.c)
	spec := &types.FileBackedVirtualDiskSpec{VirtualDiskSpec: types.VirtualDiskSpec{AdapterType: "lsiLogic", DiskType: "thin"}}
	t, err := vdm.CopyVirtualDisk(ctx, f.src, dc, f.copy, dc, spec, false)
	if err != nil {
		return err
	}
	start := time.Now()
	last := start
	_, err = t.WaitForResult(ctx, progressFunc(func(pct int32) {
		if time.Since(last) > time.Minute {
			last = time.Now()
			cp.logf("… %d %% kopiert (%s)", pct, time.Since(start).Round(time.Second))
		}
	}))
	return err
}

func (cp *checkpoint) datacenter(ctx context.Context) (*object.Datacenter, error) {
	var me mo.ManagedEntity
	ref := cp.vm.Reference()
	for i := 0; i < 20; i++ {
		if err := cp.vm.Properties(ctx, ref, []string{"parent"}, &me); err != nil {
			return nil, err
		}
		if me.Parent == nil {
			break
		}
		ref = *me.Parent
		if ref.Type == "Datacenter" {
			return object.NewDatacenter(cp.s.c, ref), nil
		}
	}
	return nil, errors.New("Rechenzentrum der VM nicht gefunden")
}

// checkSpace makes sure the copy fits on the datastore, with a reserve.
func (cp *checkpoint) checkSpace(ctx context.Context, ds *object.Datastore, need int64) error {
	var md mo.Datastore
	if err := ds.Properties(ctx, ds.Reference(), []string{"summary"}, &md); err != nil {
		return nil // unknown: try anyway
	}
	free := md.Summary.FreeSpace
	if reserve := md.Summary.Capacity / 20; free-need < reserve {
		return fmt.Errorf("auf dem Datastore %s ist zu wenig Platz für die Kopie zum Lesen (%d GiB frei, %d GiB nötig plus Reserve)",
			md.Summary.Name, free>>30, need>>30)
	}
	return nil
}

// cleanTmp deletes temporary copies of this VM left over by an aborted
// backup.
func (cp *checkpoint) cleanTmp(ctx context.Context, vm hyperv.VM) {
	seen := map[string]bool{}
	for _, f := range cp.files {
		if seen[f.ds.Reference().Value] {
			continue
		}
		seen[f.ds.Reference().Value] = true
		b, err := f.ds.Browser(ctx)
		if err != nil {
			continue
		}
		t, err := b.SearchDatastore(ctx, f.ds.Path(tmpDir), &types.HostDatastoreBrowserSearchSpec{MatchPattern: []string{snapPrefix + tmpTag(vm) + "-*.vmdk"}})
		if err != nil {
			continue
		}
		res, err := t.WaitForResult(ctx)
		if err != nil {
			continue
		}
		r, ok := res.Result.(types.HostDatastoreBrowserSearchResults)
		if !ok {
			continue
		}
		for _, fi := range r.File {
			name := fi.GetFileInfo().Path
			if strings.HasSuffix(name, "-flat.vmdk") || strings.HasSuffix(name, "-ctk.vmdk") {
				continue
			}
			if err := cp.deleteDisk(ctx, f.ds.Path(tmpDir+"/"+name)); err == nil {
				cp.logf("Alte Kopie %s eines abgebrochenen Backups gelöscht", name)
			}
		}
	}
}

func (cp *checkpoint) deleteDisk(ctx context.Context, path string) error {
	dc, err := cp.datacenter(ctx)
	if err != nil {
		return err
	}
	t, err := object.NewVirtualDiskManager(cp.s.c).DeleteVirtualDisk(ctx, path, dc)
	if err != nil {
		return err
	}
	return t.Wait(ctx)
}

type progressFunc func(int32)

func (p progressFunc) Sink() chan<- progress.Report {
	ch := make(chan progress.Report)
	go func() {
		for r := range ch {
			p(int32(r.Percentage()))
		}
	}()
	return ch
}

func (cp *checkpoint) enableCBT(ctx context.Context) error {
	t, err := cp.vm.Reconfigure(ctx, types.VirtualMachineConfigSpec{ChangeTrackingEnabled: types.NewBool(true)})
	if err != nil {
		return err
	}
	return t.Wait(ctx)
}

func (cp *checkpoint) snapshot(ctx context.Context, name string, quiesce bool) (*types.ManagedObjectReference, error) {
	t, err := cp.vm.CreateSnapshot(ctx, name, "Bastion Backup (wird nach dem Lesen gelöscht)", false, quiesce)
	if err != nil {
		return nil, err
	}
	res, err := t.WaitForResult(ctx)
	if err != nil {
		return nil, err
	}
	ref, ok := res.Result.(types.ManagedObjectReference)
	if !ok {
		return nil, errors.New("ESXi meldet keinen Snapshot")
	}
	return &ref, nil
}

// removeOld deletes snapshots left over by an aborted backup and reports
// whether there were any.
func (cp *checkpoint) removeOld(ctx context.Context, m *mo.VirtualMachine, logf func(string, ...any)) bool {
	if m.Snapshot == nil {
		return false
	}
	found := false
	var walk func([]types.VirtualMachineSnapshotTree)
	walk = func(list []types.VirtualMachineSnapshotTree) {
		for _, t := range list {
			walk(t.ChildSnapshotList)
			if strings.HasPrefix(t.Name, snapPrefix) {
				found = true
				if err := removeSnapshot(ctx, cp.s, t.Snapshot); err != nil {
					logf("Alter Snapshot %s nicht gelöscht: %v", t.Name, err)
				} else {
					logf("Alten Snapshot %s eines abgebrochenen Backups gelöscht", t.Name)
				}
			}
		}
	}
	walk(m.Snapshot.RootSnapshotList)
	return found
}

func removeSnapshot(ctx context.Context, s *session_, ref types.ManagedObjectReference) error {
	res, err := methods.RemoveSnapshot_Task(ctx, s.c, &types.RemoveSnapshot_Task{This: ref, RemoveChildren: false, Consolidate: types.NewBool(true)})
	if err != nil {
		return err
	}
	return object.NewTask(s.c, res.Returnval).Wait(ctx)
}

func (cp *checkpoint) Consistency() string  { return cp.consistency }
func (cp *checkpoint) Disks() []hyperv.Disk { return cp.disks }

// usedAreas asks Changed Block Tracking for the areas of the disk in use
// at the snapshot (change ID "*"); nil = unknown, read everything.
func (cp *checkpoint) usedAreas(ctx context.Context, f diskFile) []extent {
	if !f.cbt {
		return nil
	}
	var out []extent
	for off := int64(0); off < f.size; {
		res, err := methods.QueryChangedDiskAreas(ctx, cp.s.c, &types.QueryChangedDiskAreas{
			This: cp.vm.Reference(), Snapshot: cp.snap, DeviceKey: f.key, StartOffset: off, ChangeId: "*"})
		if err != nil {
			cp.logf("Belegte Bereiche nicht abfragbar (%v), lese die ganze Platte", err)
			return nil
		}
		info := res.Returnval
		for _, a := range info.ChangedArea {
			out = append(out, extent{a.Start, a.Length})
		}
		next := info.StartOffset + info.Length
		if next <= off {
			break
		}
		off = next
	}
	sort.Slice(out, func(i, j int) bool { return out[i].start < out[j].start })
	if out == nil {
		out = []extent{} // nothing in use
	}
	return out
}

func (cp *checkpoint) Open(d hyperv.Disk) (hyperv.DiskReader, error) {
	f, ok := cp.files[d.Path]
	if !ok {
		return nil, fmt.Errorf("Platte %s gehört nicht zum Snapshot", d.Path)
	}
	if cp.ex != nil {
		r := cp.openExport(f, cp.ex.urls[d.Path])
		cp.mu.Lock()
		if cp.open != nil {
			cp.open.Close()
		}
		cp.open = r
		cp.mu.Unlock()
		return r, nil
	}
	src := f.copy
	if src == "" {
		src = f.src // read directly (VM is off)
	}
	var p object.DatastorePath
	p.FromString(src)
	flat := strings.TrimSuffix(p.Path, ".vmdk") + "-flat.vmdk"
	r := &diskReader{c: cp.s.c.Client, url: f.ds.NewURL(flat).String(), size: f.size, areas: f.areas}
	cp.mu.Lock()
	if cp.open != nil {
		cp.open.Close()
	}
	cp.open = r
	cp.mu.Unlock()
	return r, nil
}

// Release deletes the snapshot; ESXi merges the delta files back.
func (cp *checkpoint) Release(ctx context.Context) error {
	cp.mu.Lock()
	defer cp.mu.Unlock()
	if cp.released {
		return nil
	}
	cp.released = true
	if cp.open != nil {
		cp.open.Close()
		cp.open = nil
	}
	var errs []error
	if e := cp.releaseExport(ctx); e != nil {
		errs = append(errs, e)
	}
	if cp.snap != nil {
		if e := removeSnapshot(ctx, cp.s, *cp.snap); e != nil {
			errs = append(errs, fmt.Errorf("Snapshot löschen: %w", e))
		}
	}
	for _, f := range cp.files {
		if f.copy != "" {
			if e := cp.deleteDisk(ctx, f.copy); e != nil {
				errs = append(errs, fmt.Errorf("Kopie %s löschen: %w", f.copy, e))
			}
		}
	}
	cp.s.logout()
	return errors.Join(errs...)
}

type extent struct{ start, length int64 }

// diskReader reads a disk file from the datastore over HTTPS. Reads are
// expected in ascending order: one request streams the data, a new one
// (with Range) starts only after a jump. Areas outside of areas read as
// zeros without asking the host.
type diskReader struct {
	c     *soap.Client
	url   string
	size  int64
	areas []extent // nil = all in use

	body io.ReadCloser
	pos  int64 // offset of the next byte of body
}

func (r *diskReader) Size() int64 { return r.size }

func (r *diskReader) Close() error {
	if r.body != nil {
		r.body.Close()
		r.body = nil
	}
	return nil
}

// used returns whether off is in use and how far that state lasts.
func (r *diskReader) used(off int64) (bool, int64) {
	if r.areas == nil {
		return true, r.size
	}
	i := sort.Search(len(r.areas), func(i int) bool { return r.areas[i].start+r.areas[i].length > off })
	if i == len(r.areas) {
		return false, r.size
	}
	if a := r.areas[i]; a.start <= off {
		return true, a.start + a.length
	} else {
		return false, a.start
	}
}

func (r *diskReader) ReadAt(p []byte, off int64) (int, error) {
	if off >= r.size {
		return 0, io.EOF
	}
	want := min(int64(len(p)), r.size-off)
	n := int64(0)
	for n < want {
		pos := off + n
		inUse, until := r.used(pos)
		chunk := min(want-n, until-pos)
		if !inUse {
			clear(p[n : n+chunk])
			n += chunk
			continue
		}
		if err := r.seek(pos); err != nil {
			return int(n), err
		}
		k, err := io.ReadFull(r.body, p[n:n+chunk])
		n += int64(k)
		r.pos += int64(k)
		if err != nil {
			r.Close()
			return int(n), fmt.Errorf("Lesen bei %d: %w", pos, err)
		}
	}
	if n < int64(len(p)) {
		return int(n), io.EOF
	}
	return int(n), nil
}

// seek makes body deliver the byte at off next: small gaps are read over,
// larger ones start a new request.
func (r *diskReader) seek(off int64) error {
	if r.body != nil && off >= r.pos && off-r.pos <= 4<<20 {
		if _, err := io.CopyN(io.Discard, r.body, off-r.pos); err == nil {
			r.pos = off
			return nil
		}
	}
	r.Close()
	var lastErr error
	for attempt := 0; attempt < 3; attempt++ {
		if attempt > 0 {
			time.Sleep(time.Duration(attempt) * 2 * time.Second)
		}
		req, err := http.NewRequest("GET", r.url, nil)
		if err != nil {
			return err
		}
		req.Header.Set("Range", fmt.Sprintf("bytes=%d-", off))
		res, err := r.c.Client.Do(req)
		if err != nil {
			lastErr = err
			continue
		}
		switch {
		case res.StatusCode == http.StatusPartialContent || (res.StatusCode == http.StatusOK && off == 0):
			r.body, r.pos = res.Body, off
			return nil
		case res.StatusCode == http.StatusOK:
			// no Range support: read up to the offset
			if _, err := io.CopyN(io.Discard, res.Body, off); err != nil {
				res.Body.Close()
				lastErr = err
				continue
			}
			r.body, r.pos = res.Body, off
			return nil
		default:
			res.Body.Close()
			lastErr = fmt.Errorf("Datastore antwortet %s", res.Status)
		}
	}
	return fmt.Errorf("Platte nicht lesbar: %w", lastErr)
}
