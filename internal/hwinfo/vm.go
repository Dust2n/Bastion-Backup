package hwinfo

import (
	"path"
	"strings"

	"bastion/internal/hyperv"
)

// HypervisorName names the hypervisor of a VM target or a backed-up VM
// ("proxmox" or "" / "hyperv").
func HypervisorName(kind string) string {
	switch kind {
	case "proxmox":
		return "Proxmox VE"
	case "vmware":
		return "VMware ESXi"
	}
	return "Hyper-V"
}

// VM describes the virtual hardware of a VM on the given hypervisor.
func VM(vm hyperv.VM, kind string) Hardware {
	hv := HypervisorName(kind)
	h := Hardware{Manufacturer: hv, Model: "VM " + vm.Name, Virtual: hv, Threads: vm.CPUs, Memory: vm.MemoryStartup, Firmware: "bios"}
	if vm.Generation == 2 {
		h.Firmware = "uefi"
	}
	if vm.CPU != "" {
		h.CPU = vm.CPU
	}
	if vm.Machine != "" {
		h.Model += " (" + vm.Machine + ")"
	}
	for _, d := range vm.Disks {
		name := path.Base(strings.ReplaceAll(d.Path, `\`, "/"))
		if d.Slot != "" {
			name = d.Slot + " " + name
		}
		h.Disks = append(h.Disks, HardwareDisk{Name: name, Size: d.Size})
	}
	return h
}

// VMKind names a VM by its hypervisor: "Hyper-V-VM" or "Proxmox-VM".
func VMKind(kind string) string {
	switch kind {
	case "proxmox":
		return "Proxmox-VM"
	case "vmware":
		return "VMware-VM"
	}
	return "Hyper-V-VM"
}
