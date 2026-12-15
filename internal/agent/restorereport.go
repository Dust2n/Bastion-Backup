package agent

import (
	"fmt"
	"os"

	"bastion/internal/hwinfo"
	"bastion/internal/hyperv"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

// machineNow describes this machine for a backup.
func machineNow() (*hwinfo.Hardware, string) {
	h := hwinfo.Collect()
	return &h, hwinfo.Environment()
}

// thisMachine documents the agent's own machine for a restore record.
func thisMachine() (software, environment string, hw *proto.Hardware) {
	h := hwinfo.Collect()
	return "Bastion-Agent " + proto.Version, hwinfo.Environment(), &h
}

// hostRecord documents the hypervisor host a VM is restored onto.
func hostRecord(kind string) *proto.RestoreHost {
	name, _ := os.Hostname()
	sw, env, hw := thisMachine()
	return &proto.RestoreHost{Name: name, Kind: hwinfo.HypervisorName(kind), Software: sw, Environment: env, Hardware: hw}
}

// fileItems lists the restored selection for the record, at most 20 entries.
func fileItems(volume string, paths []string) []string {
	if len(paths) == 0 {
		return []string{volume + " (vollständig)"}
	}
	var items []string
	for i, p := range paths {
		if i == 20 {
			items = append(items, fmt.Sprintf("… und %d weitere", len(paths)-20))
			break
		}
		items = append(items, volume+" "+p)
	}
	return items
}

// imageVMReport completes the record of the rescue system that ran inside
// the new VM with the host it runs on.
func imageVMReport(guest *proto.RestoreReport, kind, name, source string) *proto.RestoreReport {
	r := guest
	if r == nil {
		r = &proto.RestoreReport{Software: "Bastion-Rettungssystem (ohne Bericht)"}
	}
	r.Host = hostRecord(kind)
	if name == "" {
		name = source + "-restore"
	}
	r.Target = "VM " + name + " auf " + r.Host.Name
	if r.Hardware != nil && r.Hardware.Virtual == "" {
		r.Hardware.Virtual = r.Host.Kind
	}
	return r
}

func vmHW(vm hyperv.VM, kind string) *proto.Hardware {
	h := hwinfo.VM(vm, kind)
	return &h
}

// vmSource describes a backed-up VM and the host it ran on (vm.json and
// the backup); vm.Source is "" for Hyper-V and "proxmox" for Proxmox VE.
func vmSource(vm hyperv.VM, host string, snap *repo.Snapshot) *proto.RestoreSource {
	kind := hwinfo.HypervisorName(vm.Source)
	src := &proto.RestoreSource{Name: vm.Name, Kind: hwinfo.VMKind(vm.Source), Hardware: vmHW(vm, vm.Source),
		Host: &proto.RestoreHost{Name: host, Kind: kind}}
	if snap != nil {
		if host == "" {
			src.Host.Name = snap.Hostname
		}
		src.Host.Hardware, src.Host.Environment = snap.Machine, snap.OSVersion
	}
	return src
}
