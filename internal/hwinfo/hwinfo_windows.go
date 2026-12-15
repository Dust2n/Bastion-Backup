//go:build windows

package hwinfo

import (
	"encoding/binary"
	"fmt"
	"strings"
	"unsafe"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"

	"bastion/internal/platform"
)

var (
	kernel32         = windows.NewLazySystemDLL("kernel32.dll")
	procFirmwareTbl  = kernel32.NewProc("GetSystemFirmwareTable")
	procInstalledMem = kernel32.NewProc("GetPhysicallyInstalledSystemMemory")
	procFirmwareType = kernel32.NewProc("GetFirmwareType")
)

func rawSMBIOS() []byte {
	const rsmb = 'R'<<24 | 'S'<<16 | 'M'<<8 | 'B'
	if procFirmwareTbl.Find() != nil {
		return nil
	}
	n, _, _ := procFirmwareTbl.Call(rsmb, 0, 0, 0)
	if n == 0 || n > 1<<20 {
		return nil
	}
	buf := make([]byte, n)
	if got, _, _ := procFirmwareTbl.Call(rsmb, 0, uintptr(unsafe.Pointer(&buf[0])), n); got != n {
		return nil
	}
	return buf
}

func collect() Hardware {
	var h Hardware
	// RawSMBIOSData: calling method, major, minor, revision, length, table
	if b := rawSMBIOS(); len(b) > 8 {
		l := int(binary.LittleEndian.Uint32(b[4:8]))
		t := b[8:]
		if l < len(t) {
			t = t[:l]
		}
		s := parseSMBIOS(t, int(b[1]), int(b[2]))
		h.Manufacturer, h.Model, h.Serial, h.UUID, h.BIOS = s.manufacturer, s.model, s.serial, s.uuid, s.bios
	}
	if k, err := registry.OpenKey(registry.LOCAL_MACHINE, `HARDWARE\DESCRIPTION\System\BIOS`, registry.QUERY_VALUE); err == nil {
		if h.Manufacturer == "" {
			h.Manufacturer, _, _ = k.GetStringValue("SystemManufacturer")
		}
		if h.Model == "" {
			h.Model, _, _ = k.GetStringValue("SystemProductName")
		}
		k.Close()
	}
	if k, err := registry.OpenKey(registry.LOCAL_MACHINE, `HARDWARE\DESCRIPTION\System\CentralProcessor\0`, registry.QUERY_VALUE); err == nil {
		h.CPU, _, _ = k.GetStringValue("ProcessorNameString")
		k.Close()
	}
	var kb uint64
	if procInstalledMem.Find() == nil {
		if ok, _, _ := procInstalledMem.Call(uintptr(unsafe.Pointer(&kb))); ok != 0 {
			h.Memory = int64(kb) << 10
		}
	}
	h.Firmware = "bios"
	var ft uint32
	if procFirmwareType.Find() == nil {
		if ok, _, _ := procFirmwareType.Call(uintptr(unsafe.Pointer(&ft))); ok != 0 && ft == 2 {
			h.Firmware = "uefi"
		}
	}
	return h
}

// Environment names the operating system, "Windows PE" in the rescue
// system.
func Environment() string {
	if k, err := registry.OpenKey(registry.LOCAL_MACHINE, `SYSTEM\CurrentControlSet\Control\MiniNT`, registry.QUERY_VALUE); err == nil {
		k.Close()
		build := ""
		if k, err := registry.OpenKey(registry.LOCAL_MACHINE, `SOFTWARE\Microsoft\Windows NT\CurrentVersion`, registry.QUERY_VALUE); err == nil {
			b, _, _ := k.GetStringValue("CurrentBuild")
			ubr, _, err := k.GetIntegerValue("UBR")
			build = b
			if err == nil && b != "" {
				build = fmt.Sprintf("%s.%d", b, ubr)
			}
			k.Close()
		}
		return strings.TrimSpace("Windows PE " + build)
	}
	return platform.OSVersion()
}
