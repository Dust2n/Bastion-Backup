package layout

import (
	"regexp"
	"strings"
)

// VolumeInfo is a volume of a machine that an image backup can contain.
// The web interface lists it so a plan can leave volumes out.
type VolumeInfo struct {
	Key       string `json:"key"` // C: or /home
	Label     string `json:"label,omitempty"`
	FS        string `json:"fs,omitempty"`
	Size      int64  `json:"size"`
	Used      int64  `json:"used,omitempty"`
	Disk      int    `json:"disk"`
	DiskModel string `json:"disk_model,omitempty"`
	// SystemDisk: the volume lies on the disk with the running OS, the
	// only disk a bare-metal restore writes.
	SystemDisk bool `json:"system_disk,omitempty"`
	// Required volumes are needed to start the restored system and are
	// always backed up.
	Required bool `json:"required,omitempty"`
}

// linuxBootMounts must be in the image, otherwise the restored system
// does not start.
var linuxBootMounts = map[string]bool{"/": true, "/boot": true, "/boot/efi": true, "/efi": true, "/usr": true, "/var": true}

// BootCritical reports whether a partition is needed to start the system.
func BootCritical(os string, p Partition) bool {
	switch p.Role {
	case RoleSystem, RoleBoot, RoleESP:
		return true
	}
	return os != "windows" && p.Mount != "" && linuxBootMounts[NormVolume(os, p.Mount)]
}

// Volumes lists the backed-up volumes of a layout in disk order.
func (m *Machine) Volumes() []VolumeInfo {
	if m == nil {
		return nil
	}
	var out []VolumeInfo
	add := func(d Disk, p Partition) {
		if p.Volume == "" {
			return
		}
		out = append(out, VolumeInfo{Key: p.Volume, Label: p.Label, FS: p.FS, Size: p.Size, Used: p.Used,
			Disk: d.Number, DiskModel: d.Model, SystemDisk: d.System, Required: BootCritical(m.OS, p)})
	}
	for _, d := range m.Disks {
		for _, p := range d.Partitions {
			add(d, p)
			for _, c := range p.Children {
				add(d, c)
			}
		}
	}
	return out
}

var driveRe = regexp.MustCompile(`^([A-Za-z]):[\\/]?\*?$`)

// NormVolume brings a volume key into a comparable form: "f:\" → "F:",
// "/data/" → "/data".
func NormVolume(os, key string) string {
	key = strings.TrimSpace(key)
	if os == "windows" {
		if m := driveRe.FindStringSubmatch(key); m != nil {
			return strings.ToUpper(m[1]) + ":"
		}
		return strings.ToUpper(key)
	}
	if key != "/" {
		key = strings.TrimRight(key, "/")
	}
	return key
}

// DriveExclude reports whether an exclude pattern names a whole Windows
// drive ("F:", "F:\", "F:\*"). Such patterns cannot match inside a
// volume, so they mean the drive itself.
func DriveExclude(pattern string) (string, bool) {
	m := driveRe.FindStringSubmatch(strings.TrimSpace(pattern))
	if m == nil {
		return "", false
	}
	return strings.ToUpper(m[1]) + ":", true
}

// SkipVolumes removes the given volumes from the layout: their partitions
// keep their place in the layout but no longer reference backed-up
// content, so a restore leaves them out. Boot-critical volumes are never
// removed; they are returned in kept. skipped lists the removed keys.
func (m *Machine) SkipVolumes(keys []string) (skipped, kept []string) {
	if m == nil || len(keys) == 0 {
		return nil, nil
	}
	want := map[string]bool{}
	for _, k := range keys {
		if k = NormVolume(m.OS, k); k != "" {
			want[k] = true
		}
	}
	visit := func(p *Partition) {
		if p.Volume == "" || !want[NormVolume(m.OS, p.Volume)] {
			return
		}
		if BootCritical(m.OS, *p) {
			kept = append(kept, p.Volume)
			return
		}
		skipped = append(skipped, p.Volume)
		p.Volume = ""
	}
	for i := range m.Disks {
		for j := range m.Disks[i].Partitions {
			p := &m.Disks[i].Partitions[j]
			visit(p)
			for c := range p.Children {
				visit(&p.Children[c])
			}
		}
	}
	return skipped, kept
}
