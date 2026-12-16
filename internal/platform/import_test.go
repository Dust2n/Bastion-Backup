package platform

import (
	"encoding/binary"
	"testing"
)

func gptValue(guid [16]byte) []byte { return append([]byte("DMIO:ID:"), guid[:]...) }

func mbrValue(sig uint32, off uint64) []byte {
	b := make([]byte, 12)
	binary.LittleEndian.PutUint32(b, sig)
	binary.LittleEndian.PutUint64(b[4:], off)
	return b
}

func TestOriginalLetters(t *testing.T) {
	// GPT: {6f1a2b3c-4d5e-6f70-8192-a3b4c5d6e7f8} as stored by Windows
	g := [16]byte{0x3c, 0x2b, 0x1a, 0x6f, 0x5e, 0x4d, 0x70, 0x6f, 0x81, 0x92, 0xa3, 0xb4, 0xc5, 0xd6, 0xe7, 0xf8}
	if md, _ := parseMountedDevice(gptValue(g)); md.guid != "6f1a2b3c-4d5e-6f70-8192-a3b4c5d6e7f8" {
		t.Fatalf("GUID %q", md.guid)
	}
	disks := []psDisk{
		{Style: "GPT", Partitions: []psPart{{Offset: 1 << 20, Guid: "{11111111-0000-0000-0000-000000000000}"}, {Offset: 2 << 20, Letter: "F", Guid: "{6F1A2B3C-4D5E-6F70-8192-A3B4C5D6E7F8}"}}},
		{Style: "MBR", Signature: 0xdeadbeef, Partitions: []psPart{{Offset: 1 << 20, Letter: "G"}, {Offset: 9 << 20, Letter: "H", Label: "Archiv"}}},
	}
	devices := map[string][]byte{
		"C": gptValue(g),
		"E": mbrValue(0xdeadbeef, 1<<20),
		"D": mbrValue(0x12345678, 1<<20), // a disk that was not converted
	}
	got, warns := originalLetters(disks, devices, "F")
	if got["F"] != "C" || got["G"] != "E" || got["H"] != "F" || len(warns) != 1 {
		t.Fatalf("%v %v", got, warns)
	}

	// signatures changed by the conversion: Windows volume C:, the rest D:, E:
	got, _ = originalLetters(disks, map[string][]byte{}, "G")
	if got["G"] != "C" || got["F"] != "D" || got["H"] != "E" {
		t.Fatalf("ohne Registry: %v", got)
	}
}

func TestPSError(t *testing.T) {
	clixml := "#< CLIXML\r\n<Objs Version=\"1.1.0.1\"><Obj S=\"progress\" RefId=\"0\"><TN RefId=\"0\"><T>x</T></TN><MS><PR N=\"Record\"><AV>Module werden vorbereitet.</AV></PR></MS></Obj>" +
		"<S S=\"Error\">Mount-DiskImage : Die Datei &quot;D:\\x.vhdx&quot; wurde nicht gefunden._x000D__x000A_</S><S S=\"Error\">In Zeile:3 Zeichen:5_x000D__x000A_</S></Objs>"
	if got := psError(clixml); got != "Mount-DiskImage : Die Datei \"D:\\x.vhdx\" wurde nicht gefunden.\nIn Zeile:3 Zeichen:5" {
		t.Fatalf("%q", got)
	}
	if got := psError("Zugriff verweigert\r\n"); got != "Zugriff verweigert" {
		t.Fatalf("%q", got)
	}
}
