package repo

import (
	"fmt"
	"sort"
	"strings"

	"bastion/internal/layout"
)

// ImageDisks returns the same ordered plan on the server, host and rescue
// system. Unique, MiB-aligned capacities identify empty disks even if WinPE
// or Linux enumerates the controllers in a different order.
func (s *Snapshot) ImageDisks() ([]layout.Disk, error) {
	if s.Kind != "image" || s.Layout == nil || (s.OS != "windows" && s.OS != "linux") {
		return nil, fmt.Errorf("Nur für Windows- oder Linux-Images mit gespeichertem Partitionslayout")
	}
	if s.Layout.Firmware != "uefi" && s.Layout.Firmware != "bios" {
		return nil, fmt.Errorf("Firmware des Quellsystems unbekannt")
	}
	sizes := map[string]int64{}
	for _, v := range s.Volumes {
		if _, exists := sizes[v.Key]; exists || v.Key == "" || v.Bytes < 0 {
			return nil, fmt.Errorf("ungültiges Volume %q", v.Key)
		}
		sizes[v.Key] = v.Bytes
	}
	seen := map[string]bool{}
	used := map[int64]bool{}
	var disks []layout.Disk
	systems := 0
	for _, src := range s.Layout.Disks {
		d := layout.WithBackupSizes(src, sizes)
		d.System = false
		included, esp := false, false
		for _, part := range d.Partitions {
			for _, p := range append([]layout.Partition{part}, part.Children...) {
				if strings.ContainsAny(p.FS+p.Label+p.Type, "\r\n") || strings.Contains(p.Volume, "..") {
					return nil, fmt.Errorf("ungültige Partition")
				}
				if p.Role == layout.RoleESP && (s.OS == "windows" || p.Volume != "") {
					esp = true
				}
				if p.Volume == "" {
					continue
				}
				if _, ok := sizes[p.Volume]; !ok || seen[p.Volume] {
					return nil, fmt.Errorf("Volume %q nicht eindeutig gesichert", p.Volume)
				}
				seen[p.Volume], included = true, true
				if p.Role == layout.RoleSystem {
					d.System = true
					systems++
				}
			}
		}
		if !included {
			continue
		}
		if d.Style != "gpt" && d.Style != "mbr" || d.Size <= 0 || d.Size > 64<<40 {
			return nil, fmt.Errorf("Datenträger %d nicht unterstützt", d.Number)
		}
		if d.System && s.Layout.Firmware == "uefi" && !esp {
			return nil, fmt.Errorf("EFI-Systempartition auf dem Systemdatenträger fehlt")
		}
		if d.System && (d.Style == "gpt") != (s.Layout.Firmware == "uefi") {
			return nil, fmt.Errorf("Firmware und Partitionstabelle nicht kompatibel")
		}
		// 4 MiB steps: LVM rounds a volume up to its extents (4 MiB by
		// default) and the rescue system finds the disks by exact size
		const step = 4 * layout.MiB
		d.Size = (max(d.Size, layout.Required(d), layout.GiB) + step - 1) / step * step
		for used[d.Size] {
			d.Size += step
		}
		if d.Size > 64<<40 || d.Style == "mbr" && (len(d.Partitions) > 4 || d.Size >= 2<<40) {
			return nil, fmt.Errorf("Datenträger %d zu groß oder zu viele Partitionen", d.Number)
		}
		if _, err := layout.Scale(d, d.Size); err != nil {
			return nil, err
		}
		used[d.Size] = true
		disks = append(disks, d)
	}
	if systems != 1 || len(seen) != len(sizes) || len(disks) > 60 {
		return nil, fmt.Errorf("genau ein Systemvolume und eindeutige Zuordnung aller Volumes auf bis zu 60 Platten erforderlich")
	}
	sort.SliceStable(disks, func(i, j int) bool { return disks[i].System && !disks[j].System })
	return disks, nil
}
