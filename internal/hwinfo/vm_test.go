package hwinfo

import (
	"testing"

	"bastion/internal/hyperv"
)

func TestVMHardware(t *testing.T) {
	hv := VM(hyperv.VM{Name: "dc01", Generation: 2, CPUs: 4, MemoryStartup: 8 << 30,
		Disks: []hyperv.Disk{{Path: `D:\Hyper-V\dc01\Virtual Hard Disks\dc01.vhdx`, Size: 80 << 30}}}, "")
	if hv.Virtual != "Hyper-V" || hv.Firmware != "uefi" || hv.Threads != 4 || hv.Memory != 8<<30 || len(hv.Disks) != 1 || hv.Disks[0].Name != "dc01.vhdx" {
		t.Errorf("Hyper-V: %+v", hv)
	}
	pve := VM(hyperv.VM{Name: "web", Generation: 1, CPUs: 2, Source: "proxmox", Machine: "q35", CPU: "host",
		Disks: []hyperv.Disk{{Path: "local-lvm:vm-101-disk-0", Slot: "scsi0", Size: 32 << 30}}}, "proxmox")
	if pve.Virtual != "Proxmox VE" || pve.Firmware != "bios" || pve.Model != "VM web (q35)" || pve.CPU != "host" || pve.Disks[0].Name != "scsi0 local-lvm:vm-101-disk-0" {
		t.Errorf("Proxmox: %+v", pve)
	}
	if VMKind("proxmox") != "Proxmox-VM" || VMKind("") != "Hyper-V-VM" {
		t.Error("VMKind")
	}
}
