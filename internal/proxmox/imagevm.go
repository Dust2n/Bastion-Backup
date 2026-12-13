package proxmox

import (
	"bufio"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

// An image (system backup of a machine) becomes a new Proxmox VM like on
// Hyper-V: the VM gets blank disks, boots the Bastion rescue system from a
// CD on a temporary network and writes the image itself. Its ticket lies on
// a small FAT32 disk (bastion-vm.json). After the rescue system has shut the
// VM down, the CD, the ticket disk and the temporary network card are
// removed again.

const ticketDiskSize = 128 << 20

// isoStorage returns the first active storage for ISO images.
func (h *Host) isoStorage(ctx context.Context) (string, error) {
	out, err := h.Run(ctx, "pvesm", "status", "--content", "iso")
	if err != nil {
		return "", err
	}
	sc := bufio.NewScanner(strings.NewReader(out))
	for sc.Scan() {
		f := strings.Fields(sc.Text())
		if len(f) >= 3 && f[0] != "Name" && f[2] == "active" {
			return f[0], nil
		}
	}
	return "", errors.New("kein Speicher für ISO-Abbilder auf diesem Host")
}

// mbr is a partition table with one FAT32 (LBA) partition from 1 MiB to the
// end of a disk of size bytes.
func mbr(size int64) []byte {
	b := make([]byte, 512)
	e := b[446:]
	e[1], e[2], e[3] = 0xFE, 0xFF, 0xFF // CHS: use LBA
	e[4] = 0x0C
	e[5], e[6], e[7] = 0xFE, 0xFF, 0xFF
	binary.LittleEndian.PutUint32(e[8:], 2048)
	binary.LittleEndian.PutUint32(e[12:], uint32(size/512-2048))
	binary.LittleEndian.PutUint32(b[440:], uint32(time.Now().UnixNano())) // disk signature
	b[510], b[511] = 0x55, 0xAA
	return b
}

// BootRescue creates the blank disks and starts the rescue system in the VM.
func (b *build) BootRescue(ctx context.Context, iso io.Reader, ticket []byte) error {
	sw := b.opt.RecoverySwitch
	found := false
	for _, br := range b.h.bridges() {
		found = found || br == sw
	}
	if sw == "" || !found {
		return fmt.Errorf("Wiederherstellungsnetz %q ist keine Bridge dieses Hosts", sw)
	}
	id := strconv.Itoa(b.id)
	for _, d := range b.vm.Disks {
		w, err := b.Disk(ctx, d, d.Size)
		if err != nil {
			return err
		}
		if !w.ZeroFilled() { // old data on a thick LVM volume: the rescue system expects empty disks
			zero := make([]byte, 1<<20)
			_, err = w.WriteAt(zero, 0)
			if err == nil {
				_, err = w.WriteAt(zero, d.Size-int64(len(zero)))
			}
		}
		if e := w.Close(); err == nil {
			err = e
		}
		if err != nil {
			return err
		}
	}

	// the rescue CD on the ISO storage, named after the VM
	store, err := b.h.isoStorage(ctx)
	if err != nil {
		return err
	}
	vol := fmt.Sprintf("%s:iso/bastion-rescue-vm%d.iso", store, b.id)
	out, err := b.h.Run(ctx, "pvesm", "path", vol)
	if err != nil {
		return err
	}
	path := strings.TrimSpace(out)
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o644)
	if err != nil {
		return fmt.Errorf("Rettungs-ISO ablegen: %w", err)
	}
	b.isoPath = path
	_, err = io.Copy(f, iso)
	if e := f.Close(); err == nil {
		err = e
	}
	if err != nil {
		return fmt.Errorf("Rettungs-ISO ablegen: %w", err)
	}
	b.logf("Rettungsmedium als %s abgelegt", vol)

	// the ticket disk, attached first so that destroying the VM removes it
	name, err := b.alloc(ctx, ticketDiskSize)
	if err != nil {
		return err
	}
	if _, err := b.qm(ctx, "set", id, "--ide3", name); err != nil {
		return err
	}
	dev, devPath, err := b.open(ctx, name)
	if err != nil {
		return err
	}
	_, err = dev.WriteAt(mbr(ticketDiskSize), 0)
	if err == nil {
		_, err = dev.WriteAt(make([]byte, 1<<20), 1<<20) // no old file system signature
	}
	if e := dev.Close(); err == nil {
		err = e
	}
	if err != nil {
		return fmt.Errorf("Ticketplatte: %w", err)
	}
	if _, err := b.h.Run(ctx, "mkfs.vfat", "-F", "32", "-n", "BASTION", "--offset", "2048", devPath,
		strconv.Itoa((ticketDiskSize-1<<20)>>10)); err != nil {
		return fmt.Errorf("Ticketplatte formatieren: %w", err)
	}
	mnt, err := os.MkdirTemp("", "bastion-ticket-")
	if err != nil {
		return err
	}
	defer os.Remove(mnt)
	if _, err := b.h.Run(ctx, "mount", "-t", "vfat", "-o", "loop,offset=1048576", devPath, mnt); err != nil {
		return fmt.Errorf("Ticketplatte einhängen: %w", err)
	}
	err = os.WriteFile(filepath.Join(mnt, "bastion-vm.json"), ticket, 0o600)
	if _, e := b.h.Run(context.Background(), "umount", mnt); err == nil && e != nil {
		err = fmt.Errorf("Ticketplatte aushängen: %w", e)
	}
	if err != nil {
		return err
	}

	// WinPE and the Linux rescue system have drivers for these cards
	model := "virtio"
	if b.os == "windows" {
		model = "e1000"
	}
	if _, err := b.qm(ctx, "set", id, "--net0", model+",bridge="+sw, "--ide2", vol+",media=cdrom", "--boot", "order=ide2"); err != nil {
		return err
	}
	if _, err := b.qm(ctx, "start", id); err != nil {
		return err
	}
	b.logf("VM %d startet das Rettungssystem im Netzwerk %s", b.id, sw)
	return nil
}

// GuestStopped reports that the VM is no longer running.
func (b *build) GuestStopped(ctx context.Context) (bool, error) {
	out, err := b.qm(ctx, "status", strconv.Itoa(b.id))
	return err == nil && strings.Contains(out, "status: stopped"), err
}

// finishGuest waits until the rescue system has shut the VM down and
// removes the CD, the ticket disk and the temporary network card.
func (b *build) finishGuest(ctx context.Context) error {
	id := strconv.Itoa(b.id)
	wait, cancel := context.WithTimeout(ctx, 3*time.Minute)
	defer cancel()
	for {
		out, err := b.qm(wait, "status", id)
		if err == nil && strings.Contains(out, "status: stopped") {
			break
		}
		select {
		case <-wait.Done():
			return errors.New("VM hat sich nach dem Rettungssystem nicht ausgeschaltet")
		case <-time.After(2 * time.Second):
		}
	}
	if _, err := b.qm(ctx, "set", id, "--delete", "ide2,net0"); err != nil {
		return fmt.Errorf("Rettungsmedium entfernen: %w", err)
	}
	if _, err := b.qm(ctx, "disk", "unlink", id, "--idlist", "ide3", "--force", "1"); err != nil {
		return fmt.Errorf("Ticketplatte entfernen: %w", err)
	}
	if err := os.Remove(b.isoPath); err != nil && !os.IsNotExist(err) {
		return err
	}
	b.isoPath = ""
	if b.opt.TestOnly {
		return nil
	}
	// the network card of the restored system
	bridge, down := b.opt.Network, false
	if bridge == "" {
		if br := b.h.bridges(); len(br) > 0 {
			bridge, down = br[0], true
		}
	}
	if bridge != "" {
		v := "virtio,bridge=" + bridge
		if b.os == "windows" {
			v = "e1000,bridge=" + bridge
		}
		if down {
			v += ",link_down=1"
		}
		if _, err := b.qm(ctx, "set", id, "--net0", v); err != nil {
			return err
		}
	}
	b.logf("Rettungsmedium, Ticketplatte und Wiederherstellungsnetz entfernt")
	return nil
}
