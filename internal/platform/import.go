package platform

import (
	"encoding/binary"
	"fmt"
	"sort"
	"strings"
	"time"

	"bastion/internal/layout"
)

// Imported is a disk image (VHDX converted from another backup product)
// attached read-only for an import: its layout as on the original machine
// and the volumes to read.
type Imported struct {
	Layout    *layout.Machine
	Volumes   []VolumeSpec // Key: drive letter on the original machine, Source: where it is mounted now
	Hostname  string       // from the registry in the image
	OSVersion string
	Warnings  []string
	Time      time.Time // of the backup, if the source knows it (Acronis)
	detach    func()
}

// Detach removes the images again.
func (im *Imported) Detach() {
	if im != nil && im.detach != nil {
		im.detach()
		im.detach = nil
	}
}

// buildLayout turns the Storage module's view into a layout; windir is the
// drive letter of the Windows volume.
func buildLayout(disks []psDisk, windir string) *layout.Machine {
	m := &layout.Machine{OS: "windows"}
	for _, d := range disks {
		ld := layout.Disk{Number: d.Number, Path: fmt.Sprintf(`\\.\PhysicalDrive%d`, d.Number), Size: d.Size,
			Style: strings.ToLower(d.Style), Model: d.Model, Serial: d.Serial, System: d.System}
		for _, p := range d.Partitions {
			lp := layout.Partition{Number: p.Number, Offset: p.Offset, Size: p.Size, Active: p.Active,
				FS: strings.ToLower(p.FS), Label: p.Label}
			if p.Letter != "" {
				lp.Mount = strings.ToUpper(p.Letter) + ":"
			}
			if p.VSize > 0 {
				lp.Used = p.VSize - p.Free
			}
			gt := strings.ToLower(strings.Trim(p.GptType, "{}"))
			if ld.Style == "gpt" {
				lp.Type = gt
			} else {
				lp.Type = fmt.Sprintf("0x%02x", p.MbrType)
			}
			switch {
			case gt == gptESP || p.MbrType == 0xef:
				lp.Role = layout.RoleESP
			case gt == gptMSR:
				lp.Role = layout.RoleMSR
			case gt == gptRecovery || p.MbrType == 0x27:
				lp.Role = layout.RoleRecovery
			case lp.Mount != "" && lp.Mount == windir:
				lp.Role = layout.RoleSystem
			case ld.Style == "mbr" && p.Active && lp.Mount == "":
				lp.Role = layout.RoleBoot // "System Reserved"
			case lp.Mount != "":
				lp.Role = layout.RoleData
			default:
				lp.Role = layout.RoleOther
			}
			if lp.Mount != "" && (lp.FS == "ntfs" || lp.FS == "refs") &&
				(lp.Role == layout.RoleSystem || lp.Role == layout.RoleData) {
				lp.Volume = lp.Mount
			}
			ld.Partitions = append(ld.Partitions, lp)
		}
		m.Disks = append(m.Disks, ld)
	}
	return m
}

// psError turns PowerShell's stderr into a message: CLIXML (written when
// stderr is redirected) is reduced to its error texts, progress records
// ("Module werden für erstmalige Verwendung vorbereitet") are dropped.
func psError(stderr string) string {
	var lines []string
	for _, l := range strings.Split(strings.ReplaceAll(stderr, "\r", ""), "\n") {
		l = strings.TrimSpace(l)
		switch {
		case l == "" || l == "#< CLIXML":
		case strings.HasPrefix(l, "<Objs"):
			for _, part := range strings.Split(l, `<S S="Error">`)[1:] {
				if i := strings.Index(part, "</S>"); i >= 0 {
					t := strings.NewReplacer("_x000D_", "", "_x000A_", " ", "&lt;", "<", "&gt;", ">", "&amp;", "&", "&quot;", `"`, "&apos;", "'").Replace(part[:i])
					if t = strings.TrimSpace(t); t != "" {
						lines = append(lines, t)
					}
				}
			}
		default:
			lines = append(lines, l)
		}
	}
	return strings.Join(lines, "\n")
}

// psDisk and psPart are the Storage module's view of a disk (Windows).
type psPart struct {
	Number   int
	Offset   int64
	Size     int64
	GptType  string
	MbrType  int
	Active   bool
	Letter   string
	IsSystem bool
	IsBoot   bool
	FS       string
	Label    string
	Free     int64
	VSize    int64
	Guid     string // partition GUID (GPT), for imported disks
}

type psDisk struct {
	Number     int
	Size       int64
	Style      string
	Model      string
	Serial     string
	System     bool
	Signature  uint32 // MBR disk signature, for imported disks
	Partitions []psPart
}

// mountedDevice is a partition the original Windows knew under a drive
// letter: MBR disks are named by disk signature and offset, GPT disks by
// the partition GUID (value of HKLM\SYSTEM\MountedDevices).
type mountedDevice struct {
	signature uint32
	offset    int64
	guid      string // lower case, without braces
}

func parseMountedDevice(b []byte) (mountedDevice, bool) {
	switch {
	case len(b) == 12:
		return mountedDevice{signature: binary.LittleEndian.Uint32(b), offset: int64(binary.LittleEndian.Uint64(b[4:]))}, true
	case len(b) == 24 && string(b[:8]) == "DMIO:ID:":
		g := b[8:]
		return mountedDevice{guid: fmt.Sprintf("%08x-%04x-%04x-%x-%x", binary.LittleEndian.Uint32(g), binary.LittleEndian.Uint16(g[4:]),
			binary.LittleEndian.Uint16(g[6:]), g[8:10], g[10:16])}, true
	}
	return mountedDevice{}, false
}

func normGUID(s string) string { return strings.ToLower(strings.Trim(strings.TrimSpace(s), "{}")) }

// originalLetters gives the partitions of the imported disks (by their
// temporary letter) the drive letters they had on the original machine.
// devices maps "C:" to the raw MountedDevices value. The Windows volume
// becomes C: and other volumes the next free letters if the registry does
// not name them (disk signatures changed by the conversion).
func originalLetters(disks []psDisk, devices map[string][]byte, sysTemp string) (map[string]string, []string) {
	known := map[string]string{} // temporary -> original
	used := map[string]bool{}
	letters := make([]string, 0, len(devices))
	for l := range devices {
		letters = append(letters, l)
	}
	sort.Strings(letters)
	for _, l := range letters {
		md, ok := parseMountedDevice(devices[l])
		if !ok {
			continue
		}
		for _, d := range disks {
			for _, p := range d.Partitions {
				if p.Letter == "" {
					continue
				}
				if (md.guid != "" && md.guid == normGUID(p.Guid)) ||
					(md.guid == "" && d.Signature != 0 && md.signature == d.Signature && md.offset == p.Offset) {
					if _, done := known[p.Letter]; !done && !used[l] {
						known[p.Letter] = l
						used[l] = true
					}
				}
			}
		}
	}
	var warns []string
	if sysTemp != "" {
		if _, ok := known[sysTemp]; !ok {
			if used["C"] {
				// another volume claims C:, the registry is not trustworthy
				return guessLetters(disks, sysTemp), []string{"Laufwerksbuchstaben aus dem Image widersprüchlich, neu vergeben (Windows-Volume = C:)"}
			}
			known[sysTemp] = "C"
			used["C"] = true
		}
	}
	// letters of disks that were not imported stay theirs
	taken := map[string]bool{}
	for l := range used {
		taken[l] = true
	}
	for l := range devices {
		taken[l] = true
	}
	next := 'D'
	for _, d := range disks {
		for _, p := range d.Partitions {
			if p.Letter == "" {
				continue
			}
			if _, ok := known[p.Letter]; ok {
				continue
			}
			for next <= 'Z' && taken[string(next)] {
				next++
			}
			if next > 'Z' {
				continue
			}
			known[p.Letter] = string(next)
			taken[string(next)] = true
			warns = append(warns, fmt.Sprintf("Volume %q hatte im Image keinen Laufwerksbuchstaben, gesichert als %c:", p.Label, next))
		}
	}
	return known, warns
}

func guessLetters(disks []psDisk, sysTemp string) map[string]string {
	known := map[string]string{sysTemp: "C"}
	next := 'D'
	for _, d := range disks {
		for _, p := range d.Partitions {
			if p.Letter != "" && p.Letter != sysTemp && next <= 'Z' {
				known[p.Letter] = string(next)
				next++
			}
		}
	}
	return known
}
