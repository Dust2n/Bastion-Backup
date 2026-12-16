package vmware

import (
	"bytes"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"testing"
	"time"

	"github.com/vmware/govmomi/vim25/soap"
	"github.com/vmware/govmomi/vim25/types"
)

func TestVMFromConfig(t *testing.T) {
	unit := func(n int32) *int32 { return &n }
	on := true
	c := &types.VirtualMachineConfigInfo{
		Uuid: "4210-abcd", GuestId: "windows2019srv_64Guest", Firmware: "efi", Version: "vmx-19",
		BootOptions: &types.VirtualMachineBootOptions{EfiSecureBootEnabled: &on},
		Hardware: types.VirtualHardware{NumCPU: 4, MemoryMB: 8192, Device: []types.BaseVirtualDevice{
			&types.VirtualAHCIController{VirtualSATAController: types.VirtualSATAController{VirtualController: types.VirtualController{BusNumber: 0, VirtualDevice: types.VirtualDevice{Key: 15000}}}},
			&types.ParaVirtualSCSIController{VirtualSCSIController: types.VirtualSCSIController{VirtualController: types.VirtualController{BusNumber: 1, VirtualDevice: types.VirtualDevice{Key: 1001}}}},
			&types.VirtualLsiLogicSASController{VirtualSCSIController: types.VirtualSCSIController{VirtualController: types.VirtualController{BusNumber: 0, VirtualDevice: types.VirtualDevice{Key: 1000}}}},
			&types.VirtualDisk{CapacityInBytes: 20 << 30, VirtualDevice: types.VirtualDevice{Key: 2001, ControllerKey: 1001, UnitNumber: unit(0),
				Backing: &types.VirtualDiskFlatVer2BackingInfo{VirtualDeviceFileBackingInfo: types.VirtualDeviceFileBackingInfo{FileName: "[ds1] w/w_1.vmdk"}, DiskMode: "persistent"}}},
			&types.VirtualDisk{CapacityInBytes: 40 << 30, VirtualDevice: types.VirtualDevice{Key: 2000, ControllerKey: 1000, UnitNumber: unit(0),
				Backing: &types.VirtualDiskFlatVer2BackingInfo{VirtualDeviceFileBackingInfo: types.VirtualDeviceFileBackingInfo{FileName: "[ds1] w/w.vmdk"}, DiskMode: "persistent"}}},
			&types.VirtualDisk{CapacityInBytes: 1 << 30, VirtualDevice: types.VirtualDevice{Key: 3000, ControllerKey: 15000, UnitNumber: unit(0),
				Backing: &types.VirtualDiskFlatVer2BackingInfo{VirtualDeviceFileBackingInfo: types.VirtualDeviceFileBackingInfo{FileName: "[ds1] w/w_2.vmdk"}, DiskMode: "persistent"}}},
			&types.VirtualDisk{CapacityInBytes: 1 << 30, VirtualDevice: types.VirtualDevice{Key: 2002, ControllerKey: 1000, UnitNumber: unit(1),
				Backing: &types.VirtualDiskFlatVer2BackingInfo{VirtualDeviceFileBackingInfo: types.VirtualDeviceFileBackingInfo{FileName: "[ds1] w/ind.vmdk"}, DiskMode: "independent_persistent"}}},
			&types.VirtualVmxnet3{VirtualVmxnet: types.VirtualVmxnet{VirtualEthernetCard: types.VirtualEthernetCard{MacAddress: "00:50:56:aa:bb:cc", AddressType: "assigned",
				VirtualDevice: types.VirtualDevice{Backing: &types.VirtualEthernetCardNetworkBackingInfo{VirtualDeviceDeviceBackingInfo: types.VirtualDeviceDeviceBackingInfo{DeviceName: "VM Network"}}}}}},
			&types.VirtualTPM{},
		}},
	}
	vm, skipped := vmFromConfig("web01", c, "poweredOn")
	if vm.ID != "4210-abcd" || vm.Source != "vmware" || vm.State != "Running" || vm.Generation != 2 || !vm.SecureBoot ||
		vm.SecureBootTemplate != "MicrosoftWindows" || !vm.TPM || vm.CPUs != 4 || vm.MemoryStartup != 8<<30 {
		t.Fatalf("VM falsch: %+v", vm)
	}
	if len(skipped) != 1 {
		t.Fatalf("ausgelassen: %v", skipped)
	}
	// SCSI bus 0 (LSI SAS) → controller 0, SCSI bus 1 (PVSCSI) → 1, SATA → 2
	want := []struct {
		path, slot, opt string
		ctrl            int
	}{
		{"[ds1] w/w.vmdk", "scsi0:0", "VirtualLsiLogicSASController", 0},
		{"[ds1] w/w_1.vmdk", "scsi1:0", "ParaVirtualSCSIController", 1},
		{"[ds1] w/w_2.vmdk", "sata0:0", "VirtualAHCIController", 2},
	}
	if len(vm.Disks) != len(want) {
		t.Fatalf("Platten: %+v", vm.Disks)
	}
	for i, w := range want {
		d := vm.Disks[i]
		if d.Path != w.path || d.Slot != w.slot || d.Options != w.opt || d.ControllerNumber != w.ctrl || d.Controller != "SCSI" {
			t.Fatalf("Platte %d: %+v, erwartet %+v", i, d, w)
		}
	}
	if len(vm.NICs) != 1 || vm.NICs[0].MAC != "005056AABBCC" || vm.NICs[0].Switch != "VM Network" || vm.NICs[0].Model != "vmxnet3" {
		t.Fatalf("NIC: %+v", vm.NICs)
	}
	if !guestIsWindows(c.GuestId) || guestIsWindows("ubuntu64Guest") {
		t.Fatal("Gastsystem falsch erkannt")
	}
}

func TestDiskReader(t *testing.T) {
	data := make([]byte, 10<<20+123)
	for i := range data {
		data[i] = byte(i*7 + i>>12)
	}
	var requests int
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		requests++
		http.ServeContent(w, r, "disk-flat.vmdk", time.Time{}, bytes.NewReader(data))
	}))
	defer srv.Close()
	u, _ := url.Parse(srv.URL)
	c := soap.NewClient(u, true)
	read := func(areas []extent, step int) []byte {
		r := &diskReader{c: c, url: srv.URL + "/folder/x", size: int64(len(data)), areas: areas}
		defer r.Close()
		var out []byte
		buf := make([]byte, step)
		for off := int64(0); off < r.Size(); {
			n, err := r.ReadAt(buf, off)
			out = append(out, buf[:n]...)
			off += int64(n)
			if err == io.EOF {
				break
			}
			if err != nil {
				t.Fatal(err)
			}
		}
		return out
	}
	if got := read(nil, 1<<20); !bytes.Equal(got, data) {
		t.Fatal("ganze Platte falsch gelesen")
	}
	if requests != 1 {
		t.Fatalf("%d Anfragen für einen durchgehenden Lauf", requests)
	}
	// only two areas in use: the rest reads as zeros, a far jump starts a
	// new request
	areas := []extent{{100, 5000}, {8 << 20, 1 << 20}}
	want := make([]byte, len(data))
	for _, a := range areas {
		copy(want[a.start:a.start+a.length], data[a.start:a.start+a.length])
	}
	requests = 0
	if got := read(areas, 3<<20+17); !bytes.Equal(got, want) {
		t.Fatal("belegte Bereiche falsch gelesen")
	}
	if requests != 2 {
		t.Fatalf("%d Anfragen, erwartet 2", requests)
	}
	if got := read([]extent{}, 1<<20); !bytes.Equal(got, make([]byte, len(data))) || requests != 2 {
		t.Fatal("leere Platte muss ohne Anfrage Nullen liefern")
	}
}

func TestDeltaDisk(t *testing.T) {
	for name, want := range map[string]bool{
		"[ds1] web/web.vmdk": false, "[ds1] web/web_1.vmdk": false, "[ds1] web/web-000002.vmdk": true, "[ds1] web/web_1-000001.vmdk": true,
	} {
		if deltaDisk.MatchString(name) != want {
			t.Errorf("%s: %v", name, !want)
		}
	}
}
