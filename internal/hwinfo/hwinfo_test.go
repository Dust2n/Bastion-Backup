package hwinfo

import "testing"

// structure builds one SMBIOS structure: formatted area and strings.
func structure(typ byte, formatted []byte, strs ...string) []byte {
	b := append([]byte{typ, byte(4 + len(formatted)), 0, 0}, formatted...)
	for _, s := range strs {
		b = append(append(b, s...), 0)
	}
	if len(strs) == 0 {
		b = append(b, 0)
	}
	return append(b, 0)
}

func TestParseSMBIOS(t *testing.T) {
	bios := structure(0, []byte{1, 2, 0, 0, 3}, "Dell Inc.", "1.18.0", "03/12/2025")
	uuid := []byte{0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff}
	sys := structure(1, append([]byte{1, 2, 0, 3}, uuid...), "Dell Inc.", "OptiPlex 7010", "ABC1234")
	end := structure(127, nil)
	s := parseSMBIOS(append(append(bios, sys...), end...), 3, 4)
	if s.manufacturer != "Dell Inc." || s.model != "OptiPlex 7010" || s.serial != "ABC1234" {
		t.Fatalf("Systemwerte falsch: %+v", s)
	}
	if s.bios != "Dell Inc. 1.18.0 03/12/2025" {
		t.Errorf("BIOS = %q", s.bios)
	}
	if s.uuid != "00112233-4455-6677-8899-AABBCCDDEEFF" {
		t.Errorf("UUID = %q", s.uuid)
	}
	// before SMBIOS 2.6 the UUID is stored in network order
	if old := parseSMBIOS(sys, 2, 4); old.uuid != "33221100-5544-7766-8899-AABBCCDDEEFF" {
		t.Errorf("UUID SMBIOS 2.4 = %q", old.uuid)
	}
}

func TestParseSMBIOSBroken(t *testing.T) {
	for _, b := range [][]byte{nil, {1}, {1, 2, 0, 0}, {1, 200, 0, 0, 5}, structure(1, []byte{9, 9, 9, 9})} {
		parseSMBIOS(b, 3, 0) // must not panic
	}
	if s := parseSMBIOS(structure(1, append([]byte{1, 2, 0, 0}, make([]byte, 16)...), "A", "B"), 3, 0); s.uuid != "" {
		t.Errorf("Null-UUID nicht verworfen: %q", s.uuid)
	}
}

func TestVirtualAndClean(t *testing.T) {
	cases := map[[2]string]string{
		{"Microsoft Corporation", "Virtual Machine"}:  "Hyper-V",
		{"QEMU", "Standard PC (Q35 + ICH9, 2009)"}:    "KVM/QEMU",
		{"VMware, Inc.", "VMware20,1"}:                "VMware",
		{"Microsoft Corporation", "Surface Laptop 5"}: "",
		{"LENOVO", "20XW0026GE"}:                      "",
		{"innotek GmbH", "VirtualBox"}:                "VirtualBox",
	}
	for in, want := range cases {
		if got := Virtual(in[0], in[1]); got != want {
			t.Errorf("Virtual(%q, %q) = %q, erwartet %q", in[0], in[1], got, want)
		}
	}
	if clean(" To Be Filled By O.E.M. ") != "" || clean("System Serial Number") != "" || clean("PF2X  4K1") != "PF2X 4K1" {
		t.Error("clean entfernt Platzhalter nicht richtig")
	}
}

func TestCollectLocal(t *testing.T) {
	h := Collect()
	if h.Threads < 1 || (h.Firmware != "uefi" && h.Firmware != "bios" && h.Firmware != "") {
		t.Errorf("unplausibel: %+v", h)
	}
	t.Logf("%+v · %s", h, Environment())
}

func TestMachineID(t *testing.T) {
	a := Hardware{Manufacturer: "Dell Inc.", Model: "OptiPlex 3070", Serial: "30ZGG53", UUID: "4C4C4544-0030-5A10-8047-B3C04F473533"}
	b := Hardware{Manufacturer: "Dell Inc.", Model: "Precision Tower 3420", Serial: "7XK1234", UUID: "4C4C4544-0058-4B10-8031-B7C04F313233"}
	if MachineID(a) == "" || len(MachineID(a)) != 16 || MachineID(a) != MachineID(a) || MachineID(a) == MachineID(b) {
		t.Errorf("%q %q", MachineID(a), MachineID(b))
	}
	same := a
	same.CPU, same.Memory = "anders", 1 // RAM or CPU upgrades keep the identity
	if MachineID(same) != MachineID(a) {
		t.Error("Kennung hängt von CPU/RAM ab")
	}
	if MachineID(Hardware{Manufacturer: "QEMU"}) != "" {
		t.Error("Kennung ohne UUID und Seriennummer")
	}
}
