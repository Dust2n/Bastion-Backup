package agent

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"time"

	"bastion/internal/hyperv"
	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

type imageBuild interface {
	BootRescue(context.Context, io.Reader, []byte) error
}

// guestWatch lets the host notice a VM that stopped without a result of the
// rescue system (crashed, killed for lack of memory, switched off by hand).
type guestWatch interface {
	GuestStopped(context.Context) (bool, error)
}

// restoreImageVM returns the description of the new VM and the restore
// record of the rescue system that wrote it (nil from older media).
func (a *Agent) restoreImageVM(ctx context.Context, rep *reporter, target hyperv.Target, snap *repo.Snapshot, opt hyperv.RestoreOptions) (desc string, record *proto.RestoreReport, err error) {
	disks, err := snap.ImageDisks()
	if err != nil {
		return "", nil, err
	}
	if opt.RecoverySwitch == "" || opt.CPUs < 1 || opt.MemoryMiB < 2048 {
		return "", nil, fmt.Errorf("unvollständiges Image-Ziel")
	}
	info, err := target.Info(ctx)
	if err != nil {
		return "", nil, err
	}
	vm := hyperv.VM{Name: opt.Name, CPUs: opt.CPUs, MemoryStartup: int64(opt.MemoryMiB) << 20, Generation: 1}
	if snap.Layout.Firmware == "uefi" {
		vm.Generation = 2
	}
	// the guest system decides the virtual hardware on Proxmox; Windows
	// boots its rescue system (WinPE) and itself with Secure Boot
	opt.OSType = "linux"
	if snap.OS == "windows" {
		opt.OSType = "windows"
		vm.SecureBoot = vm.Generation == 2 && info.Kind == "proxmox"
		vm.SecureBootTemplate = "MicrosoftWindows"
	}
	for i, d := range disks {
		disk := hyperv.Disk{Path: fmt.Sprintf("Disk-%02d.vhdx", i), Size: d.Size, Data: layout.DataSize(d), Controller: "SCSI", Location: i}
		if i == 0 && vm.Generation == 1 {
			disk.Controller = "IDE"
		}
		vm.Disks = append(vm.Disks, disk)
		rep.Log("Datenträger %d → %s (%d MiB)", d.Number, disk.Path, d.Size>>20)
	}
	ctx, cancel := context.WithTimeout(ctx, 48*time.Hour)
	defer cancel()
	media := "linux"
	if snap.OS == "windows" {
		media = "winpe"
	}
	rep.Set(func(p *proto.Progress) { p.Message = "Bereite Rettungsmedium und VM vor" })
	rep.Log("Lade Rettungsmedium %s", media)
	resp, err := a.c.Do(ctx, "GET", "/api/agent/download/rescue/bastion-rescue-"+media+".iso", nil, "")
	if err != nil {
		return "", nil, fmt.Errorf("Rettungs-ISO %s: %w", media, err)
	}
	defer resp.Body.Close()
	build, err := target.Create(ctx, vm, opt, rep.Log)
	if err != nil {
		return "", nil, err
	}
	probe, supported := build.(hyperv.BootProbe)
	complete := false
	defer func() {
		if opt.TestOnly && supported {
			cleanup, stop := context.WithTimeout(context.Background(), 5*time.Minute)
			defer stop()
			if e := probe.RemoveTest(cleanup); e != nil {
				err = fmt.Errorf("%s · Bereinigung fehlgeschlagen, Test-VM %s prüfen: %w", fmt.Sprint(desc, err), opt.Name, e)
			} else {
				rep.Log("Test-VM %s entfernt", opt.Name)
				desc += " · Testkopie entfernt"
			}
			return
		}
		if !complete {
			cleanup, stop := context.WithTimeout(context.Background(), 5*time.Minute)
			defer stop()
			build.Abort(cleanup)
		}
	}()
	if opt.TestOnly && !supported {
		return "", nil, fmt.Errorf("Kein Starttest auf diesem Ziel möglich")
	}
	guest, ok := build.(imageBuild)
	if !ok {
		return "", nil, fmt.Errorf("Ziel unterstützt keinen Image-Restore")
	}
	path := fmt.Sprintf("/api/agent/jobs/%d/guest", rep.job)
	var ticket proto.RestoreTicket
	if _, err := a.c.JSON(ctx, "POST", path, nil, &ticket); err != nil {
		return "", nil, err
	}
	if ticket.SnapshotID != snap.ID || ticket.JobID != rep.job || !ticket.ImageVM || ticket.Token == "" {
		return "", nil, fmt.Errorf("ungültiges VM-Ticket")
	}
	ticket.Server, ticket.Fingerprint, ticket.Hypervisor = a.cfg.Server, a.cfg.Fingerprint, info.Kind
	data, err := json.Marshal(ticket)
	if err != nil {
		return "", nil, err
	}
	if err := guest.BootRescue(ctx, resp.Body, data); err != nil {
		return "", nil, fmt.Errorf("Rettungsstart: %w", err)
	}
	rep.Set(func(p *proto.Progress) { p.Message = "Warte auf das Rettungssystem" })
	rep.Log("Warte auf das Rettungssystem im Netzwerk %s", opt.RecoverySwitch)
	ticker := time.NewTicker(4 * time.Second)
	defer ticker.Stop()
	deadline := time.Now().Add(15 * time.Minute)
	var previous proto.Progress
	watch, _ := build.(guestWatch)
	stopped := 0
	for tick := 1; ; tick++ {
		select {
		case <-ctx.Done():
			return "", nil, ctx.Err()
		case <-ticker.C:
		}
		var state proto.GuestState
		poll, stop := context.WithTimeout(ctx, 15*time.Second)
		_, err := a.c.JSON(poll, "GET", path, nil, &state)
		stop()
		if err == nil && state.Result != nil {
			if !state.Result.Success {
				return "", nil, fmt.Errorf("Rettungssystem: %s", state.Result.Message)
			}
			record = state.Result.Report
			break
		}
		// every 20 s: is the VM still running? The rescue system reports its
		// result before it switches the VM off, so off without a result twice
		// in a row is an error
		if watch != nil && tick%5 == 0 {
			if off, err := watch.GuestStopped(ctx); err == nil && off {
				stopped++
			} else {
				stopped = 0
			}
			if stopped >= 2 {
				return "", nil, fmt.Errorf("die VM ist aus, ohne dass das Rettungssystem ein Ergebnis gemeldet hat (kein DHCP oder kein Zugriff auf Bastion im Rettungsnetz? zu wenig Arbeitsspeicher auf dem Host?)")
			}
		}
		pr := state.Progress
		if err == nil && (pr.Message != previous.Message || pr.Percent != previous.Percent || pr.Bytes != previous.Bytes) {
			deadline = time.Now().Add(30 * time.Minute)
			previous = pr
			rep.Set(func(p *proto.Progress) { *p = pr })
		}
		if time.Now().After(deadline) {
			return "", nil, fmt.Errorf("keine Rückmeldung vom Rettungssystem, ISO, DHCP und Serverzugriff prüfen")
		}
	}
	rep.Set(func(p *proto.Progress) {
		p.Percent = 98
		p.Message = "Entferne Rettungsmedium"
		if opt.Cluster != "" {
			p.Message += " und registriere Clusterrolle"
		}
	})
	rep.Log("Image geschrieben, entferne Rettungsmedium und Ticketplatte")
	desc, err = build.Finish(ctx)
	if err == nil && opt.TestOnly {
		rep.Log("%s · Rettungsnetz entfernt", desc)
		r := confirmBoot(ctx, rep, probe, snap.Hostname)
		if !r.Success {
			return "", nil, fmt.Errorf("%s", r.Message)
		}
		return r.Message, record, nil
	}
	complete = err == nil
	return desc, record, err
}
