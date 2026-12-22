package rescue

import (
	"context"
	"fmt"
	"runtime"
	"strings"

	"bastion/internal/layout"
	"bastion/internal/repo"
)

func virtualDisk(model string) bool {
	model = strings.ToLower(strings.TrimSpace(model))
	return strings.HasSuffix(model, "virtual disk") || strings.HasSuffix(model, "virtual hd") || strings.HasSuffix(model, "qemu harddisk")
}

// hypervisorName is shown in the progress of an image restored as a VM.
func hypervisorName(kind string) string {
	if kind == "proxmox" {
		return "Proxmox"
	}
	return "Hyper-V"
}

func matchGuestDisks(src []layout.Disk, available []TargetDisk) ([]TargetDisk, error) {
	out := make([]TargetDisk, len(src))
	used := map[int]bool{}
	for i, d := range src {
		count := 0
		for _, t := range available {
			if t.Size == d.Size {
				out[i] = t
				count++
			}
		}
		if count != 1 || used[out[i].Number] {
			return nil, fmt.Errorf("Datenträger %d nicht eindeutig zuordenbar", d.Number)
		}
		used[out[i].Number] = true
	}
	return out, nil
}

func (s *session) restoreGuest(ctx context.Context, snap *repo.Snapshot) error {
	if snap.ID != s.ticket.SnapshotID || s.info.JobID != s.ticket.JobID || snap.OS != runtime.GOOS {
		return fmt.Errorf("Rettungsmedium oder Ticket passt nicht zum Image")
	}
	src, err := snap.ImageDisks()
	if err != nil {
		return err
	}
	if firmware() != snap.Layout.Firmware {
		return fmt.Errorf("falsche VM-Generation")
	}
	disks, err := listDisks()
	if err != nil {
		return err
	}
	targets, err := matchGuestDisks(src, disks)
	if err != nil {
		return err
	}
	plans := make([][]layout.Planned, len(src))
	for i, d := range src {
		if err := checkEmptyGuestDisk(targets[i]); err != nil {
			return err
		}
		plans[i], err = layout.Scale(d, targets[i].Size)
		if err != nil {
			return err
		}
	}
	var total int64
	for _, v := range snap.Volumes {
		total += v.Bytes
		if len(v.Tree) > 0 {
			if _, err := s.c.GetChunk(ctx, v.Tree[0]); err != nil {
				return err
			}
		}
	}
	hv := hypervisorName(s.ticket.Hypervisor)
	s.prog = s.ui.progress("Image als " + hv + "-VM")
	for _, t := range targets {
		s.wrote(t)
	}
	s.progress(2, "Erstelle Partitionen auf den neuen virtuellen Festplatten")
	mounted, err := partitionGuestDisks(targets, src, plans)
	defer unmountAll(mounted)
	if err != nil {
		return err
	}
	if err := s.writeVolumes(ctx, snap, mounted, total); err != nil {
		return err
	}
	s.progress(97, "Bereite "+hv+"-Treiber und Bootloader vor")
	if err := s.guestIdentity(ctx, mounted, src[0], snap); err != nil {
		return err
	}
	if err := prepareGuest(mounted, src[0], s.ticket.Hypervisor); err != nil {
		return err
	}
	if err := makeBootable(&targets[0], src[0], plans[0], mounted, snap); err != nil {
		return err
	}
	s.markRestored(mounted, src[0], snap)
	return flushVolumes(mounted)
}
