// Package hyperv reads virtual machines of a Hyper-V host for backup. Its
// types (Host, VM, Checkpoint) are shared by the Proxmox VE host (package
// proxmox).
//
// A backup of a VM works like this:
//  1. List returns the VMs and their hardware settings.
//  2. Checkpoint creates a recovery checkpoint. Running Windows guests with
//     integration services flush their applications through VSS in the
//     guest first (application consistent); other guests are crash
//     consistent. From then on the VM writes into new differencing disks,
//     and the disks of the checkpoint do not change any more.
//  3. Open attaches such a disk read-only and returns its raw content.
//  4. Release removes the checkpoint; Hyper-V merges the differencing disks
//     back while the VM keeps running.
package hyperv

import (
	"context"
	"io"
)

// Host is a hypervisor whose virtual machines are backed up.
type Host interface {
	List(ctx context.Context) ([]VM, error)
	Checkpoint(ctx context.Context, vm VM, logf func(string, ...any)) (Checkpoint, error)
}

// VM describes a virtual machine with the settings needed to create it again.
type VM struct {
	ID         string `json:"id"`
	Name       string `json:"name"`
	State      string `json:"state"`
	Generation int    `json:"generation"`
	Version    string `json:"version,omitempty"`
	Path       string `json:"path,omitempty"` // configuration folder

	CPUs          int   `json:"cpus"`
	MemoryStartup int64 `json:"memory_startup"`
	DynamicMemory bool  `json:"dynamic_memory,omitempty"`
	MemoryMinimum int64 `json:"memory_minimum,omitempty"`
	MemoryMaximum int64 `json:"memory_maximum,omitempty"`

	SecureBoot         bool   `json:"secure_boot,omitempty"`
	SecureBootTemplate string `json:"secure_boot_template,omitempty"`
	TPM                bool   `json:"tpm,omitempty"`

	NICs  []NIC  `json:"nics,omitempty"`
	Disks []Disk `json:"disks,omitempty"`

	// Source is the hypervisor the VM was backed up from: "" = Hyper-V,
	// "proxmox" = Proxmox VE. The fields below are only set for Proxmox
	// and let a restore on Proxmox recreate the original hardware.
	Source  string `json:"source,omitempty"`
	OSType  string `json:"os_type,omitempty"` // Proxmox ostype (win11, l26, …)
	SCSIHW  string `json:"scsihw,omitempty"`
	Machine string `json:"machine,omitempty"`
	CPU     string `json:"cpu,omitempty"`   // Proxmox CPU model (cpu option)
	Agent   string `json:"agent,omitempty"` // QEMU guest agent option
}

type NIC struct {
	Name      string `json:"name"`
	Switch    string `json:"switch,omitempty"`
	MAC       string `json:"mac,omitempty"`
	StaticMAC bool   `json:"static_mac,omitempty"`
	VLAN      int    `json:"vlan,omitempty"`
	Model     string `json:"model,omitempty"` // Proxmox: virtio, e1000, …
}

// Disk is a virtual hard disk attached to a VM.
type Disk struct {
	Path             string `json:"path"`
	Controller       string `json:"controller"` // SCSI | IDE
	ControllerNumber int    `json:"controller_number"`
	Location         int    `json:"location"`
	Size             int64  `json:"size,omitempty"` // virtual size, filled in by Open
	// Data is what a restore writes on a thin volume or dynamic VHDX
	// (estimated from an image); 0 = the whole disk.
	Data int64 `json:"data,omitempty"`
	// Slot is the Proxmox bus slot (scsi0, sata1, virtio0, …) and Options
	// its settings without the volume (discard=on,ssd=1); Proxmox only.
	Slot    string `json:"slot,omitempty"`
	Options string `json:"options,omitempty"`
}

// Checkpoint is a frozen state of one VM.
type Checkpoint interface {
	// Consistency is "application", "crash" or "offline" (VM was not running).
	Consistency() string
	// Disks are the virtual disks of the checkpoint (paths point to the
	// frozen files, not to the ones the VM is writing to now).
	Disks() []Disk
	Open(d Disk) (DiskReader, error)
	// Release removes the checkpoint. It is safe to call more than once.
	Release(ctx context.Context) error
}

// DiskReader gives access to the raw content of a virtual disk.
type DiskReader interface {
	io.ReaderAt
	io.Closer
	Size() int64
}

// TestSpace is the space the disks of a test VM take: their data on thin
// storage (where known), otherwise their full size.
func TestSpace(disks []Disk, thin bool) int64 {
	var n int64
	for _, d := range disks {
		if thin && d.Data > 0 && d.Data < d.Size {
			n += d.Data
		} else {
			n += d.Size
		}
	}
	return n
}
