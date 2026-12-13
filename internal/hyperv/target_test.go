package hyperv

import "testing"

func TestBootDisksIDE(t *testing.T) {
	// Proxmox BIOS VM with VirtIO disks → Hyper-V generation 1
	vm := VM{Generation: 1, Disks: []Disk{{Path: "a", Controller: "SCSI", Location: 0}, {Path: "b", Controller: "SCSI", Location: 1}}}
	d := BootDisksIDE(vm)
	if d[0].Controller != "IDE" || d[0].Location != 0 || d[1].Controller != "SCSI" || d[1].Location != 0 {
		t.Fatalf("gen1: %+v", d)
	}
	if vm.Disks[0].Controller != "SCSI" {
		t.Fatal("Original verändert")
	}
	// Hyper-V generation 1 keeps its layout
	vm = VM{Generation: 1, Disks: []Disk{{Path: "a", Controller: "IDE"}, {Path: "b", Controller: "SCSI", Location: 3}}}
	if d := BootDisksIDE(vm); d[1].Location != 3 {
		t.Fatalf("hyper-v gen1: %+v", d)
	}
}

func TestDiskBaseName(t *testing.T) {
	for in, want := range map[string]string{
		`E:\VMs\GUEST01.vhdx`:           "GUEST01",
		`nest-thin:vm-100-disk-1`:       "vm-100-disk-1",
		`local:100/vm-100-disk-0.qcow2`: "vm-100-disk-0",
		`rbd:base-9-disk-0/vm-9-disk-1`: "vm-9-disk-1",
		`Disk-00.vhdx`:                  "Disk-00",
		`x:.`:                           "disk",
		`C:\VMs\a "b"?.avhdx`:           "a _b__",
	} {
		if got := DiskBaseName(in); got != want {
			t.Errorf("%s: %q, erwartet %q", in, got, want)
		}
	}
}
