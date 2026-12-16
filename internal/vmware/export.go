package vmware

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"github.com/vmware/govmomi/nfc"
	"github.com/vmware/govmomi/object"
	"github.com/vmware/govmomi/view"
	"github.com/vmware/govmomi/vim25/mo"
	"github.com/vmware/govmomi/vim25/types"

	"bastion/internal/hyperv"
)

// ESXi does not hand out the disks of a running VM (they stay locked), and
// a single host cannot export a snapshot. It does export a VM that is off:
// a helper VM without CPU load or network gets the frozen disks of the
// snapshot (no copy, opened read-only by the export) and is exported over
// NFC. The helper is only unregistered afterwards, never destroyed, as
// destroying it would delete the disks of the original.

const helperPrefix = "bastion-helper-"

var timeSleep = func(attempt int) { time.Sleep(time.Duration(attempt) * 3 * time.Second) }

type exportState struct {
	helper *object.VirtualMachine
	dir    string // "[ds] bastion-helper-…", deleted on release
	lease  *nfc.Lease
	stop   context.CancelFunc
	total  int64
	read   atomic.Int64
	urls   map[string]*url.URL // by hyperv.Disk.Path
}

// helperName is the name of the helper VM of vm.
func helperName(vm hyperv.VM) string { return helperPrefix + tmpTag(vm) }

// export registers the helper VM with the disks of the snapshot and starts
// the export.
func (cp *checkpoint) export(ctx context.Context, vm hyperv.VM) error {
	var loc mo.VirtualMachine
	if err := cp.vm.Properties(ctx, cp.vm.Reference(), []string{"resourcePool", "parent"}, &loc); err != nil {
		return fmt.Errorf("Ressourcenpool und Ordner der VM: %w", err)
	}
	if loc.ResourcePool == nil || loc.Parent == nil {
		return errors.New("Ressourcenpool oder Ordner der VM unbekannt")
	}
	if len(cp.disks) > 4*15 {
		return errors.New("zu viele Platten für eine Hilfs-VM")
	}
	first := cp.files[cp.disks[0].Path]
	spec := types.VirtualMachineConfigSpec{
		Name: helperName(vm), GuestId: "otherGuest64", NumCPUs: 1, MemoryMB: 16,
		Annotation: "Bastion Backup: Hilfs-VM zum Lesen von " + vm.Name + ". Wird nach dem Backup entfernt. Nicht starten.",
		Files:      &types.VirtualMachineFileInfo{VmPathName: "[" + first.ds.Name() + "]"},
	}
	units := map[string][2]int32{} // disk path -> bus, unit
	for i, d := range cp.disks {
		bus, unit := int32(i/15), int32(i%15)
		if unit >= 7 {
			unit++ // 7 is the controller
		}
		if unit == 0 || i == 0 {
			spec.DeviceChange = append(spec.DeviceChange, &types.VirtualDeviceConfigSpec{
				Operation: types.VirtualDeviceConfigSpecOperationAdd,
				Device: &types.VirtualLsiLogicSASController{VirtualSCSIController: types.VirtualSCSIController{
					SharedBus: types.VirtualSCSISharingNoSharing,
					VirtualController: types.VirtualController{BusNumber: bus,
						VirtualDevice: types.VirtualDevice{Key: 1000 + bus}}}}})
		}
		f := cp.files[d.Path]
		spec.DeviceChange = append(spec.DeviceChange, &types.VirtualDeviceConfigSpec{
			Operation: types.VirtualDeviceConfigSpecOperationAdd,
			Device: &types.VirtualDisk{CapacityInBytes: f.size, VirtualDevice: types.VirtualDevice{
				Key: 2000 + int32(i), ControllerKey: 1000 + bus, UnitNumber: types.NewInt32(unit),
				Backing: &types.VirtualDiskFlatVer2BackingInfo{DiskMode: string(types.VirtualDiskModePersistent),
					VirtualDeviceFileBackingInfo: types.VirtualDeviceFileBackingInfo{FileName: f.src}}}}})
		units[d.Path] = [2]int32{bus, unit}
	}
	t, err := object.NewFolder(cp.s.c, *loc.Parent).CreateVM(ctx, spec, object.NewResourcePool(cp.s.c, *loc.ResourcePool), nil)
	if err != nil {
		return fmt.Errorf("Hilfs-VM anlegen: %w", err)
	}
	res, err := t.WaitForResult(ctx)
	if err != nil {
		return fmt.Errorf("Hilfs-VM anlegen: %w", err)
	}
	ex := &exportState{helper: object.NewVirtualMachine(cp.s.c, res.Result.(types.ManagedObjectReference)), urls: map[string]*url.URL{}}
	cp.ex = ex
	var hm mo.VirtualMachine
	if err := ex.helper.Properties(ctx, ex.helper.Reference(), []string{"config.files.vmPathName"}, &hm); err == nil && hm.Config != nil {
		ex.dir = helperDir(hm.Config.Files.VmPathName)
	}

	if ex.lease, err = ex.helper.Export(ctx); err != nil {
		return fmt.Errorf("Export starten: %w", err)
	}
	info, err := ex.lease.Wait(ctx, nil)
	if err != nil {
		return fmt.Errorf("Export: %w", err)
	}
	// the host ends a lease without progress after a few minutes
	lctx, stop := context.WithCancel(context.Background())
	ex.stop, ex.total = stop, max(1, info.TotalDiskCapacityInKB*1024)
	go func() {
		tick := time.NewTicker(10 * time.Second)
		defer tick.Stop()
		for {
			select {
			case <-lctx.Done():
				return
			case <-tick.C:
				ex.lease.Progress(lctx, int32(min(99, ex.read.Load()*100/ex.total)))
			}
		}
	}()
	var items []nfc.FileItem
	for _, it := range info.Items {
		if strings.HasSuffix(it.Path, ".vmdk") || strings.HasSuffix(it.URL.Path, ".vmdk") {
			items = append(items, it)
		}
	}
	// the device key ends in "<bus>:<unit>", e.g. "/vm-2/VirtualLsiLogicSASController0:1"
	for path, bu := range units {
		for _, it := range items {
			if k := deviceUnit.FindStringSubmatch(it.DeviceId); k != nil && k[1] == strconv.Itoa(int(bu[0])) && k[2] == strconv.Itoa(int(bu[1])) {
				ex.urls[path] = it.URL
			}
		}
	}
	if len(ex.urls) != len(cp.disks) && len(items) == len(cp.disks) {
		for i, d := range cp.disks { // in the order of the devices
			ex.urls[d.Path] = items[i].URL
		}
	}
	if len(ex.urls) != len(cp.disks) {
		return fmt.Errorf("Export liefert %d von %d Platten", len(items), len(cp.disks))
	}
	return nil
}

var deviceUnit = regexp.MustCompile(`(\d+):(\d+)$`)

// helperDir returns the folder of a helper VM from its .vmx path, or ""
// if it is not one (then nothing is deleted).
func helperDir(vmx string) string {
	i := strings.LastIndex(vmx, "/")
	if i < 0 {
		return ""
	}
	dir := vmx[:i]
	var p object.DatastorePath
	if !p.FromString(dir) || !strings.HasPrefix(p.Path, helperPrefix) || strings.Contains(p.Path, "/") {
		return ""
	}
	return dir
}

// openExport returns a reader of an exported disk.
func (cp *checkpoint) openExport(f diskFile, u *url.URL) *exportReader {
	ex := cp.ex
	r := &exportReader{size: f.size}
	r.open = func() (io.ReadCloser, error) {
		req, err := http.NewRequest("GET", u.String(), nil)
		if err != nil {
			return nil, err
		}
		res, err := cp.s.c.Client.Client.Do(req)
		if err != nil {
			return nil, err
		}
		if res.StatusCode != http.StatusOK {
			res.Body.Close()
			return nil, fmt.Errorf("Export antwortet %s", res.Status)
		}
		return &progressBody{res.Body, &ex.read}, nil
	}
	return r
}

type progressBody struct {
	io.ReadCloser
	n *atomic.Int64
}

func (p *progressBody) Read(b []byte) (int, error) {
	n, err := p.ReadCloser.Read(b)
	p.n.Add(int64(n))
	return n, err
}

// releaseExport ends the export and removes the helper VM.
func (cp *checkpoint) releaseExport(ctx context.Context) error {
	ex := cp.ex
	if ex == nil {
		return nil
	}
	cp.ex = nil
	if ex.stop != nil {
		ex.stop()
	}
	if ex.lease != nil {
		if err := ex.lease.Complete(ctx); err != nil {
			ex.lease.Abort(ctx, nil)
		}
	}
	return cp.removeHelper(ctx, ex.helper, ex.dir)
}

// removeHelper unregisters a helper VM (while an export ends the host
// refuses for a moment) and deletes its folder.
func (cp *checkpoint) removeHelper(ctx context.Context, helper *object.VirtualMachine, dir string) error {
	var err error
	for attempt := 0; attempt < 12; attempt++ {
		if attempt > 0 {
			select {
			case <-ctx.Done():
				return ctx.Err()
			case <-time.After(10 * time.Second):
			}
		}
		if err = helper.Unregister(ctx); err == nil {
			break
		}
	}
	if err != nil {
		return fmt.Errorf("Hilfs-VM abmelden: %w", err)
	}
	if dir == "" {
		return nil
	}
	dc, err := cp.datacenter(ctx)
	if err != nil {
		return err
	}
	t, err := object.NewFileManager(cp.s.c).DeleteDatastoreFile(ctx, dir, dc)
	if err == nil {
		err = t.Wait(ctx)
	}
	if err != nil {
		return fmt.Errorf("Ordner der Hilfs-VM %s löschen: %w", dir, err)
	}
	return nil
}

// removeOldHelpers removes helper VMs of vm left over by an aborted backup.
func (cp *checkpoint) removeOldHelpers(ctx context.Context, vm hyperv.VM) {
	v, err := view.NewManager(cp.s.c).CreateContainerView(ctx, cp.s.c.ServiceContent.RootFolder, []string{"VirtualMachine"}, true)
	if err != nil {
		return
	}
	defer v.Destroy(ctx)
	var vms []mo.VirtualMachine
	if err := v.Retrieve(ctx, []string{"VirtualMachine"}, []string{"name", "config.files.vmPathName", "runtime.powerState"}, &vms); err != nil {
		return
	}
	for _, h := range vms {
		if h.Name != helperName(vm) || h.Runtime.PowerState != types.VirtualMachinePowerStatePoweredOff {
			continue
		}
		dir := ""
		if h.Config != nil {
			dir = helperDir(h.Config.Files.VmPathName)
		}
		if err := cp.removeHelper(ctx, object.NewVirtualMachine(cp.s.c, h.Reference()), dir); err != nil {
			cp.logf("Alte Hilfs-VM %s nicht entfernt: %v", h.Name, err)
		} else {
			cp.logf("Alte Hilfs-VM %s eines abgebrochenen Backups entfernt", h.Name)
		}
	}
}
