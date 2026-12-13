package agent

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"path"
	"strings"
	"time"

	"bastion/internal/hyperv"
	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/proxmox"
	"bastion/internal/repo"
	"bastion/internal/transfer"
)

func (a *Agent) vmTarget() hyperv.Target {
	if a.cfg.VMTarget != nil {
		return a.cfg.VMTarget
	}
	if t := hyperv.NewTarget(); t != nil {
		return t
	}
	if h := proxmox.New(); h != nil {
		return h
	}
	return nil
}

// restoreVM creates a VM from the VM volume of a backup: the settings come
// from vm.json, the blocks of each disk are written straight into a new
// virtual disk of the target, without an intermediate file.
func (a *Agent) restoreVM(ctx context.Context, rep *reporter, p proto.RestoreVMParams) proto.JobResult {
	target := a.vmTarget()
	if target == nil {
		return proto.JobResult{Message: "Dieser Rechner ist weder ein Hyper-V- noch ein Proxmox-Host"}
	}
	snap, err := a.c.Snapshot(ctx, p.SnapshotID)
	if err != nil {
		return proto.JobResult{Message: err.Error()}
	}
	if snap.Kind == "image" {
		desc, err := a.restoreImageVM(ctx, rep, target, snap, p.RestoreOptions)
		if err != nil {
			return proto.JobResult{Message: err.Error()}
		}
		return proto.JobResult{Success: true, Message: desc}
	}
	var vol *repo.Volume
	for i := range snap.Volumes {
		if snap.Volumes[i].Key == p.Volume {
			vol = &snap.Volumes[i]
		}
	}
	if vol == nil || vol.FS != "hyperv" {
		return proto.JobResult{Message: "VM " + p.Volume + " nicht im Backup"}
	}
	get := func(ctx context.Context, id repo.ID) ([]byte, error) { return a.c.GetChunk(ctx, id) }

	// 1. settings
	mw := &memWriter{files: map[string][]byte{}}
	if _, err := transfer.RestoreVolume(ctx, get, *vol, mw, []string{"vm.json"}, nil); err != nil {
		return proto.JobResult{Message: "vm.json lesen: " + err.Error()}
	}
	var meta VMMeta
	if err := json.Unmarshal(mw.files["vm.json"], &meta); err != nil {
		return proto.JobResult{Message: "vm.json im Backup nicht lesbar: " + err.Error()}
	}
	if p.Name == "" {
		p.Name = meta.VM.Name + "-restore"
	}
	byFile := map[string]hyperv.Disk{}
	for _, d := range meta.VM.Disks {
		if f, ok := meta.Files[d.Path]; ok {
			byFile["disks/"+f] = d
		}
	}

	// 2. VM and disks
	rep.Log("Lege VM %s an (aus %s von %s, %s)", p.Name, meta.VM.Name, meta.Host, meta.Time.Local().Format("02.01.2006 15:04"))
	build, err := target.Create(ctx, meta.VM, p.RestoreOptions, rep.Log)
	if err != nil {
		return proto.JobResult{Message: err.Error()}
	}
	ok := false
	defer func() {
		if !ok {
			rep.Log("Räume die halb angelegte VM wieder ab")
			actx, cancel := context.WithTimeout(context.Background(), 5*time.Minute)
			build.Abort(actx)
			cancel()
		}
	}()
	dw := &diskWriter{ctx: ctx, build: build, disks: byFile}
	st, err := transfer.RestoreVolume(ctx, get, *vol, dw, []string{"disks"}, func(s transfer.RestoreStats) {
		rep.Set(func(pr *proto.Progress) {
			pr.Files, pr.Bytes, pr.Total = s.Files, s.Bytes, vol.Bytes
			if vol.Bytes > 0 {
				pr.Percent = min(99, float64(s.Bytes)*100/float64(vol.Bytes))
			}
		})
	})
	if err == nil && len(st.Errors) > 0 {
		err = errors.New(strings.Join(st.Errors, "; "))
	}
	if err != nil {
		return proto.JobResult{Message: err.Error()}
	}
	if dw.count == 0 {
		return proto.JobResult{Message: "Im Backup dieser VM ist keine Platte"}
	}

	// 3. finish
	desc, err := build.Finish(ctx)
	if err != nil {
		return proto.JobResult{Message: err.Error()}
	}
	ok = true
	msg := fmt.Sprintf("%s: %d Platte(n), %s gelesen, %s geschrieben", desc, dw.count, layout.Human(st.Bytes), layout.Human(dw.written))
	if p.Network == "" && len(meta.VM.NICs) > 0 {
		msg += "; Netzwerkkarten ohne Verbindung"
	}
	return proto.JobResult{Success: true, Message: msg}
}

// memWriter keeps small files (vm.json) in memory.
type memWriter struct{ files map[string][]byte }

func (w *memWriter) Write(n *repo.Node, content io.Reader) error {
	if n.Type != repo.TypeFile || content == nil {
		return nil
	}
	b, err := io.ReadAll(io.LimitReader(content, 16<<20))
	w.files[n.Path] = b
	return err
}
func (w *memWriter) Finish() error { return nil }

// diskWriter writes each disk file of the backup into a new virtual disk.
type diskWriter struct {
	ctx     context.Context
	build   hyperv.Build
	disks   map[string]hyperv.Disk
	count   int
	written int64
}

func (w *diskWriter) Write(n *repo.Node, content io.Reader) error {
	if n.Type != repo.TypeFile {
		return nil
	}
	d, ok := w.disks[n.Path]
	if !ok {
		if content != nil {
			io.Copy(io.Discard, content)
		}
		return nil
	}
	if d.Size == 0 || d.Size < n.Size {
		d.Size = n.Size
	}
	disk, err := w.build.Disk(w.ctx, d, n.Size)
	if err != nil {
		return err
	}
	var written int64
	if content != nil {
		written, err = copyBlocks(disk, content, disk.ZeroFilled())
	}
	if e := disk.Close(); err == nil {
		err = e
	}
	if err != nil {
		return fmt.Errorf("%s: %w", path.Base(n.Path), err)
	}
	w.count++
	w.written += written
	return nil
}
func (w *diskWriter) Finish() error { return nil }

var zeroBlock = make([]byte, vmBlockSize)

// copyBlocks writes r to w in blocks of vmBlockSize. With skipZero, blocks
// of zeros are left out: on a new dynamic or thin disk they read as zeros
// anyway, and an unused area costs no space. It returns the bytes written.
func copyBlocks(w io.WriterAt, r io.Reader, skipZero bool) (int64, error) {
	buf := make([]byte, vmBlockSize)
	var off, written int64
	for {
		n, err := io.ReadFull(r, buf)
		if n > 0 {
			if !skipZero || !bytes.Equal(buf[:n], zeroBlock[:n]) {
				if _, err := w.WriteAt(buf[:n], off); err != nil {
					return written, err
				}
				written += int64(n)
			}
			off += int64(n)
		}
		if err == io.EOF || err == io.ErrUnexpectedEOF {
			return written, nil
		}
		if err != nil {
			return written, err
		}
	}
}
