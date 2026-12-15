// Package hwinfo describes the machine Bastion runs on, for the restore
// records: manufacturer, model, serial number, firmware, CPU and memory.
package hwinfo

import (
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"runtime"
	"strings"
)

// Hardware describes a machine: the source of a backup or the target of
// a restore.
type Hardware struct {
	Manufacturer string `json:"manufacturer,omitempty"`
	Model        string `json:"model,omitempty"`
	Serial       string `json:"serial,omitempty"`
	UUID         string `json:"uuid,omitempty"`
	BIOS         string `json:"bios,omitempty"`     // vendor, version and date
	Firmware     string `json:"firmware,omitempty"` // uefi | bios
	// Virtual names the hypervisor of a virtual machine; empty = physical
	Virtual string         `json:"virtual,omitempty"`
	CPU     string         `json:"cpu,omitempty"`
	Threads int            `json:"threads,omitempty"`
	Memory  int64          `json:"memory,omitempty"`
	Disks   []HardwareDisk `json:"disks,omitempty"` // disks written to
}

type HardwareDisk struct {
	Name   string `json:"name,omitempty"` // e.g. "Datenträger 0" or a VHDX
	Model  string `json:"model,omitempty"`
	Serial string `json:"serial,omitempty"`
	Size   int64  `json:"size,omitempty"`
}

// Collect describes this machine. Missing values stay empty; it never
// fails: the record must not endanger the restore it documents.
func Collect() (h Hardware) {
	defer func() {
		if recover() != nil {
			h = Hardware{Threads: runtime.NumCPU()}
		}
	}()
	h = collect()
	h.Manufacturer, h.Model, h.Serial = clean(h.Manufacturer), clean(h.Model), clean(h.Serial)
	h.UUID, h.BIOS, h.CPU = clean(h.UUID), strings.TrimSpace(h.BIOS), strings.Join(strings.Fields(h.CPU), " ")
	if h.Threads == 0 {
		h.Threads = runtime.NumCPU()
	}
	h.Virtual = Virtual(h.Manufacturer, h.Model)
	return h
}

// Virtual names the hypervisor from the SMBIOS manufacturer and model;
// empty for physical machines.
func Virtual(manufacturer, model string) string {
	m, p := strings.ToLower(manufacturer), strings.ToLower(model)
	switch {
	case strings.Contains(m, "microsoft") && strings.Contains(p, "virtual"):
		return "Hyper-V"
	case strings.Contains(m, "vmware") || strings.Contains(p, "vmware"):
		return "VMware"
	case strings.Contains(m, "qemu") || strings.Contains(p, "kvm") || strings.Contains(p, "standard pc ("):
		return "KVM/QEMU"
	case strings.Contains(m, "innotek") || strings.Contains(p, "virtualbox"):
		return "VirtualBox"
	case strings.Contains(m, "xen"):
		return "Xen"
	case strings.Contains(m, "parallels"):
		return "Parallels"
	}
	return ""
}

// clean drops the placeholders many vendors put into SMBIOS fields.
func clean(v string) string {
	v = strings.Join(strings.Fields(v), " ")
	switch strings.ToLower(v) {
	case "", "to be filled by o.e.m.", "default string", "system serial number", "system product name",
		"system manufacturer", "not specified", "not applicable", "none", "0", "00000000-0000-0000-0000-000000000000",
		"ffffffff-ffff-ffff-ffff-ffffffffffff", "o.e.m.", "oem":
		return ""
	}
	return v
}

// smbios holds the values read from the raw SMBIOS table.
type smbios struct {
	manufacturer, model, serial, uuid, bios string
}

// parseSMBIOS reads the BIOS (type 0) and system (type 1) structures from a
// raw SMBIOS structure table, as Windows (RSMB without its 8 byte header)
// and Linux (/sys/firmware/dmi/tables/DMI) deliver it.
func parseSMBIOS(t []byte, major, minor int) smbios {
	var r smbios
	for len(t) >= 4 {
		typ, n := t[0], int(t[1])
		if n < 4 || n > len(t) {
			break
		}
		f := t[:n]
		// the strings follow the formatted area, ended by two zero bytes
		end := n
		for end+1 < len(t) && !(t[end] == 0 && t[end+1] == 0) {
			end++
		}
		strs := strings.Split(string(t[n:min(end, len(t))]), "\x00")
		str := func(off int) string {
			if off >= len(f) || f[off] == 0 || int(f[off]) > len(strs) {
				return ""
			}
			return strings.TrimSpace(strs[f[off]-1])
		}
		switch typ {
		case 0:
			r.bios = strings.Join(strings.Fields(strings.Join([]string{str(4), str(5), str(8)}, " ")), " ")
		case 1:
			r.manufacturer, r.model, r.serial = str(4), str(5), str(7)
			if len(f) >= 24 {
				r.uuid = smbiosUUID(f[8:24], major, minor)
			}
		case 127:
			return r
		}
		t = t[min(end+2, len(t)):]
	}
	return r
}

// smbiosUUID formats the system UUID; from SMBIOS 2.6 on the first three
// fields are little endian.
func smbiosUUID(b []byte, major, minor int) string {
	allSame := true
	for _, c := range b {
		allSame = allSame && c == b[0]
	}
	if allSame && (b[0] == 0 || b[0] == 0xff) {
		return ""
	}
	a, c, d := binary.BigEndian.Uint32(b), binary.BigEndian.Uint16(b[4:]), binary.BigEndian.Uint16(b[6:])
	if major > 2 || major == 2 && minor >= 6 {
		a, c, d = binary.LittleEndian.Uint32(b), binary.LittleEndian.Uint16(b[4:]), binary.LittleEndian.Uint16(b[6:])
	}
	return strings.ToUpper(fmt.Sprintf("%08x-%04x-%04x-%x-%x", a, c, d, b[8:10], b[10:16]))
}

// MachineID identifies a machine by its SMBIOS UUID and serial number
// (manufacturer and model only tell apart vendors using the same
// placeholder). Empty when the firmware provides neither.
func MachineID(h Hardware) string {
	if h.UUID == "" && h.Serial == "" {
		return ""
	}
	sum := sha256.Sum256([]byte(strings.ToLower(strings.Join([]string{h.UUID, h.Serial, h.Manufacturer, h.Model}, "|"))))
	return hex.EncodeToString(sum[:8])
}
