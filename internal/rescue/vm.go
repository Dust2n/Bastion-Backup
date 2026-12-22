package rescue

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"path"
	"time"

	"bastion/internal/hwinfo"
	"bastion/internal/hyperv"
	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/repo"
	"bastion/internal/transfer"
)

// A VM from a Hyper-V backup is restored by writing its virtual disks,
// block for block, onto disks of the machine the rescue system runs on: a
// new VM on any hypervisor or real hardware. Nothing is partitioned or
// adapted; the disks are exact copies, so the machine needs the firmware
// of the VM (generation 2: UEFI, generation 1: BIOS).

const rawBlock = 1 << 20

// vmMeta is the part of vm.json (written by the agent) used here.
type vmMeta struct {
	VM    hyperv.VM         `json:"vm"`
	Host  string            `json:"host"`
	Files map[string]string `json:"files"`
}

// rawTarget is a whole disk opened for writing.
type rawTarget interface {
	io.WriterAt
	// Zero makes n bytes at off read as zeros, without writing them where
	// the disk can (discard on SSDs and thin volumes).
	Zero(off, n int64) error
	// Finish runs after the last write (flush, partition table re-read,
	// backup GPT moved to the end of a larger disk).
	Finish() error
	Close() error
}

type memFiles struct{ files map[string][]byte }

func (w *memFiles) Write(n *repo.Node, content io.Reader) error {
	if n.Type != repo.TypeFile || content == nil {
		return nil
	}
	b, err := io.ReadAll(io.LimitReader(content, 16<<20))
	w.files[n.Path] = b
	return err
}
func (w *memFiles) Finish() error { return nil }

// vmDisk is one virtual disk of the VM with its file in the backup.
type vmDisk struct {
	disk hyperv.Disk
	file string // disks/<name>.raw
	size int64
}

func (s *session) restoreVM(ctx context.Context) error {
	snap := s.info.Snapshot
	var vol *repo.Volume
	for i := range snap.Volumes {
		v := &snap.Volumes[i]
		if v.FS == "hyperv" && (v.Key == s.info.Volume || (s.info.Volume == "" && len(snap.Volumes) == 1)) {
			vol = v
		}
	}
	if vol == nil {
		return beforeWipe{fmt.Errorf("VM %q nicht im Backup", s.info.Volume)}
	}
	get := func(ctx context.Context, id repo.ID) ([]byte, error) { return s.c.GetChunk(ctx, id) }
	mf := &memFiles{files: map[string][]byte{}}
	if _, err := transfer.RestoreVolume(ctx, get, *vol, mf, []string{"vm.json"}, nil); err != nil {
		return beforeWipe{fmt.Errorf("Backup-Daten nicht abrufbar: %w", err)}
	}
	var meta vmMeta
	if err := json.Unmarshal(mf.files["vm.json"], &meta); err != nil {
		return beforeWipe{fmt.Errorf("vm.json im Backup nicht lesbar: %v", err)}
	}
	var disks []vmDisk
	for _, d := range hyperv.SortDisks(meta.VM.Disks) {
		if f, ok := meta.Files[d.Path]; ok {
			disks = append(disks, vmDisk{disk: d, file: "disks/" + f, size: d.Size})
		}
	}
	if len(disks) == 0 {
		return beforeWipe{errors.New("im Backup dieser VM ist keine Platte")}
	}
	say("VM %s von %s, Generation %d, %d Platte(n)", meta.VM.Name, meta.Host, meta.VM.Generation, len(disks))

	// one target disk per virtual disk; the boot disk first
	targets, err := listDisks()
	if err != nil {
		return beforeWipe{fmt.Errorf("Datenträger auflisten: %w", err)}
	}
	chosen := map[int]bool{}
	plan := make([]*TargetDisk, len(disks))
	for i, d := range disks {
		var free []TargetDisk
		for _, t := range targets {
			if !chosen[t.Number] {
				free = append(free, t)
			}
		}
		t, err := s.chooseRaw(free, d, i == 0, len(disks))
		if err != nil {
			return beforeWipe{err}
		}
		if t == nil {
			say("Platte %s wird übersprungen", path.Base(d.file))
			continue
		}
		chosen[t.Number] = true
		plan[i] = t
	}

	var total int64
	lines := []string{fmt.Sprintf("Backup:  VM %s von %s vom %s", meta.VM.Name, meta.Host, serverTime(snap.Time).Format("02.01.2006 15:04")), ""}
	for i, d := range disks {
		if plan[i] == nil {
			continue
		}
		total += d.size
		lines = append(lines, fmt.Sprintf("  %s %d:%d (%s)  →  Datenträger %d · %s · %s",
			d.disk.Controller, d.disk.ControllerNumber, d.disk.Location, layout.Human(d.size), plan[i].Number, plan[i].Model, layout.Human(plan[i].Size)))
	}
	if w := firmwareWarning(meta.VM.Generation, firmware()); w != "" {
		lines = append(lines, "", w)
	}
	lines = append(lines, "", "ALLE DATEN auf den gewählten Datenträgern werden gelöscht!")
	if !s.ui.confirm("Wiederherstellung starten", lines, "JA") {
		return beforeWipe{errors.New("vom Benutzer abgebrochen")}
	}

	s.prog = s.ui.progress("Wiederherstellung von " + meta.VM.Name)
	for _, t := range plan {
		if t != nil {
			s.wrote(*t)
		}
	}
	byFile := map[string]int{}
	for i, d := range disks {
		if plan[i] != nil {
			byFile[d.file] = i
		}
	}
	w := &rawWriter{s: s, plan: plan, disks: disks, byFile: byFile, total: total}
	_, err = transfer.RestoreVolume(ctx, get, *vol, w, []string{"disks"}, nil)
	if err != nil {
		return err
	}
	if w.count == 0 {
		return errors.New("keine Platte geschrieben")
	}
	s.items = append(s.items, "VM "+meta.VM.Name)
	kind := hwinfo.HypervisorName(meta.VM.Source)
	vmHW := hwinfo.VM(meta.VM, meta.VM.Source)
	s.source = &proto.RestoreSource{Name: meta.VM.Name, Kind: hwinfo.VMKind(meta.VM.Source), Hardware: &vmHW,
		Host: &proto.RestoreHost{Name: meta.Host, Kind: kind, Hardware: snap.Machine, Environment: snap.OSVersion}}
	s.bytes += total
	return nil
}

// firmwareWarning says when the machine booted the rescue system in a
// firmware mode the VM cannot start in.
func firmwareWarning(gen int, fw string) string {
	switch {
	case gen == 2 && fw != "uefi":
		return "Achtung: Die VM startet mit UEFI (Generation 2), dieser Rechner läuft im BIOS-Modus. Vor dem Neustart auf UEFI umstellen."
	case gen != 2 && fw == "uefi":
		return "Achtung: Die VM startet mit BIOS (Generation 1), dieser Rechner läuft mit UEFI. Vor dem Neustart auf BIOS/CSM umstellen."
	}
	return ""
}

// chooseRaw lets the user pick the disk for one virtual disk. Further
// disks may be skipped (nil).
func (s *session) chooseRaw(disks []TargetDisk, d vmDisk, boot bool, count int) (*TargetDisk, error) {
	what := fmt.Sprintf("Platte %s %d:%d (%s)", d.disk.Controller, d.disk.ControllerNumber, d.disk.Location, layout.Human(d.size))
	if boot {
		what += ", Startplatte"
	}
	info := []string{"Auf diesen Datenträger wird " + what + " geschrieben.", fmt.Sprintf("Benötigt mindestens %s.", layout.Human(d.size))}
	if !boot {
		info = append(info, "Esc: diese Platte überspringen.")
	}
	rows := make([][]string, len(disks))
	for i, t := range disks {
		ok := "passt"
		if t.Size < d.size {
			ok = "zu klein"
		}
		serial := t.Serial
		if serial == "" {
			serial = "–"
		}
		rows[i] = []string{fmt.Sprintf("%d", t.Number), layout.Human(t.Size), t.Model, serial, ok}
	}
	for {
		if len(disks) == 0 {
			if boot {
				return nil, errors.New("kein Datenträger für die Startplatte vorhanden")
			}
			return nil, nil
		}
		title := "Zieldatenträger wählen"
		if count > 1 {
			title = "Zieldatenträger für " + path.Base(d.file)
		}
		n := s.ui.selectRow(title, info, []string{"Nr.", "Größe", "Modell", "Seriennummer", "Status"}, rows, []int{4, 10, 28, 18, 8})
		if n < 0 {
			if boot {
				return nil, errors.New("vom Benutzer abgebrochen")
			}
			return nil, nil
		}
		if disks[n].Size < d.size {
			s.ui.message("Zu klein", []string{fmt.Sprintf("Datenträger %d hat %s, benötigt werden mindestens %s.", disks[n].Number, layout.Human(disks[n].Size), layout.Human(d.size))}, true, 0)
			continue
		}
		return &disks[n], nil
	}
}

// rawWriter writes the disk files of the backup onto the target disks.
type rawWriter struct {
	s      *session
	plan   []*TargetDisk
	disks  []vmDisk
	byFile map[string]int
	total  int64
	done   int64
	count  int
}

func (w *rawWriter) Write(n *repo.Node, content io.Reader) error {
	if n.Type != repo.TypeFile {
		return nil
	}
	i, ok := w.byFile[n.Path]
	if !ok {
		if content != nil {
			io.Copy(io.Discard, content)
		}
		return nil
	}
	t := w.plan[i]
	if n.Size > t.Size {
		return fmt.Errorf("%s ist größer als Datenträger %d", path.Base(n.Path), t.Number)
	}
	w.s.progress(pct(w.done, w.total), fmt.Sprintf("Schreibe %s auf Datenträger %d", path.Base(n.Path), t.Number))
	dst, err := openRaw(t)
	if err != nil {
		return fmt.Errorf("Datenträger %d öffnen: %w", t.Number, err)
	}
	base := w.done
	last, lastScreen := time.Now(), time.Now()
	written, err := copyRaw(dst, content, n.Size, t.Size, func(off int64) {
		if time.Since(lastScreen) < time.Second {
			return
		}
		lastScreen = time.Now()
		all := base + off
		rate := w.s.speed(all)
		eta := "–"
		if rate > 0 && w.total > all {
			eta = (time.Duration(float64(w.total-all)/rate) * time.Second).Round(time.Second).String()
		}
		if w.s.prog != nil {
			w.s.prog.set(pct(all, w.total), fmt.Sprintf("%s · %s von %s", path.Base(n.Path), layout.Human(all), layout.Human(w.total)),
				fmt.Sprintf("Tempo %s/s · Restzeit %s · läuft seit %s", layout.Human(int64(rate)), eta, time.Since(w.s.start).Round(time.Second)))
		}
		if time.Since(last) > 5*time.Second {
			last = time.Now()
			w.s.report(pct(all, w.total), fmt.Sprintf("%s: %s von %s · %s/s", path.Base(n.Path), layout.Human(off), layout.Human(n.Size), layout.Human(int64(rate))))
		}
	})
	if err == nil {
		err = dst.Finish()
	}
	if e := dst.Close(); err == nil {
		err = e
	}
	if err != nil {
		return fmt.Errorf("Datenträger %d: %w", t.Number, err)
	}
	w.done += n.Size
	w.count++
	w.s.progress(pct(w.done, w.total), fmt.Sprintf("%s geschrieben (%s mit Daten)", path.Base(n.Path), layout.Human(written)))
	return nil
}
func (w *rawWriter) Finish() error { return nil }

var zeros = make([]byte, rawBlock)

// copyRaw writes size bytes from r onto dst in blocks; zero blocks go
// through dst.Zero. On a larger disk the first MiB behind the copy is
// cleared, so that no stale partition table of the old content is found
// there. It returns the bytes with data.
func copyRaw(dst rawTarget, r io.Reader, size, diskSize int64, prog func(int64)) (int64, error) {
	buf := make([]byte, rawBlock)
	var off, written int64
	for off < size {
		n, err := io.ReadFull(r, buf[:min(int64(rawBlock), size-off)])
		if n > 0 {
			if bytes.Equal(buf[:n], zeros[:n]) {
				if err := dst.Zero(off, int64(n)); err != nil {
					return written, err
				}
			} else {
				if _, err := dst.WriteAt(buf[:n], off); err != nil {
					return written, err
				}
				written += int64(n)
			}
			off += int64(n)
			prog(off)
		}
		if err == io.EOF || err == io.ErrUnexpectedEOF {
			break
		}
		if err != nil {
			return written, err
		}
	}
	if off != size {
		return written, fmt.Errorf("Backup endet nach %s statt %s", layout.Human(off), layout.Human(size))
	}
	if diskSize > size {
		// the end of the disk too: there an old backup GPT may be left
		if err := dst.Zero(size, min(int64(rawBlock), diskSize-size)); err != nil {
			return written, err
		}
		if tail := diskSize - rawBlock; tail > size+rawBlock {
			if err := dst.Zero(tail, rawBlock); err != nil {
				return written, err
			}
		}
	}
	return written, nil
}

// zeroWriter is the fallback for Zero: write the zeros.
func zeroWriter(w io.WriterAt, off, n int64) error {
	for n > 0 {
		c := min(n, int64(rawBlock))
		if _, err := w.WriteAt(zeros[:c], off); err != nil {
			return err
		}
		off, n = off+c, n-c
	}
	return nil
}
