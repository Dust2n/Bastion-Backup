package agent

import (
	"testing"

	"bastion/internal/hwinfo"
	"bastion/internal/hyperv"
	"bastion/internal/repo"
)

// A VM backed up on Proxmox VE is described as Proxmox VM with the host's
// hardware from the backup, whatever hypervisor it is restored onto.
func TestVMSource(t *testing.T) {
	snap := &repo.Snapshot{Hostname: "pve01", OSVersion: "Debian GNU/Linux 13", Machine: &hwinfo.Hardware{Manufacturer: "Dell Inc.", Serial: "ABC"}}
	src := vmSource(hyperv.VM{Name: "web", Source: "proxmox", CPUs: 2}, "", snap)
	if src.Name != "web" || src.Kind != "Proxmox-VM" || src.Host.Name != "pve01" || src.Host.Hardware.Serial != "ABC" ||
		src.Host.Environment != "Debian GNU/Linux 13" || src.Hardware.Virtual != "Proxmox VE" {
		t.Errorf("%+v %+v", src, src.Host)
	}
	if src := vmSource(hyperv.VM{Name: "dc01"}, "HV01", nil); src.Kind != "Hyper-V-VM" || src.Host.Name != "HV01" || src.Host.Hardware != nil {
		t.Errorf("ohne Backup-Daten: %+v", src)
	}
}
