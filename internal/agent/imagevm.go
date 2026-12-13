package agent

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"time"

	"bastion/internal/hyperv"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

type imageBuild interface {
	BootRescue(context.Context, io.Reader, []byte) error
}

func (a *Agent) restoreImageVM(ctx context.Context, rep *reporter, target hyperv.Target, snap *repo.Snapshot, opt hyperv.RestoreOptions) (string, error) {
	disks, err := snap.ImageDisks()
	if err != nil {
		return "", err
	}
	if opt.Cluster == "" || opt.CSV == "" || opt.RecoverySwitch == "" || opt.CPUs < 1 || opt.MemoryMiB < 2048 {
		return "", fmt.Errorf("unvollständiges Image-Ziel")
	}
	vm := hyperv.VM{Name: opt.Name, CPUs: opt.CPUs, MemoryStartup: int64(opt.MemoryMiB) << 20, Generation: 1}
	if snap.Layout.Firmware == "uefi" {
		vm.Generation = 2
	}
	for i, d := range disks {
		disk := hyperv.Disk{Path: fmt.Sprintf("Disk-%02d.vhdx", i), Size: d.Size, Controller: "SCSI", Location: i}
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
		return "", fmt.Errorf("Rettungs-ISO %s: %w", media, err)
	}
	defer resp.Body.Close()
	build, err := target.Create(ctx, vm, opt, rep.Log)
	if err != nil {
		return "", err
	}
	complete := false
	defer func() {
		if !complete {
			cleanup, stop := context.WithTimeout(context.Background(), 5*time.Minute)
			defer stop()
			build.Abort(cleanup)
		}
	}()
	guest, ok := build.(imageBuild)
	if !ok {
		return "", fmt.Errorf("Ziel unterstützt keinen Image-Restore")
	}
	path := fmt.Sprintf("/api/agent/jobs/%d/guest", rep.job)
	var ticket proto.RestoreTicket
	if _, err := a.c.JSON(ctx, "POST", path, nil, &ticket); err != nil {
		return "", err
	}
	if ticket.SnapshotID != snap.ID || ticket.JobID != rep.job || !ticket.ImageVM || ticket.Token == "" {
		return "", fmt.Errorf("ungültiges VM-Ticket")
	}
	ticket.Server, ticket.Fingerprint = a.cfg.Server, a.cfg.Fingerprint
	data, err := json.Marshal(ticket)
	if err != nil {
		return "", err
	}
	if err := guest.BootRescue(ctx, resp.Body, data); err != nil {
		return "", fmt.Errorf("Rettungsstart: %w", err)
	}
	rep.Set(func(p *proto.Progress) { p.Message = "Warte auf das Rettungssystem" })
	rep.Log("Warte auf das Rettungssystem im Netzwerk %s", opt.RecoverySwitch)
	ticker := time.NewTicker(4 * time.Second)
	defer ticker.Stop()
	deadline := time.Now().Add(15 * time.Minute)
	var previous proto.Progress
	for {
		select {
		case <-ctx.Done():
			return "", ctx.Err()
		case <-ticker.C:
		}
		var state proto.GuestState
		poll, stop := context.WithTimeout(ctx, 15*time.Second)
		_, err := a.c.JSON(poll, "GET", path, nil, &state)
		stop()
		if err == nil && state.Result != nil {
			if !state.Result.Success {
				return "", fmt.Errorf("Rettungssystem: %s", state.Result.Message)
			}
			break
		}
		pr := state.Progress
		if err == nil && (pr.Message != previous.Message || pr.Percent != previous.Percent || pr.Bytes != previous.Bytes) {
			deadline = time.Now().Add(30 * time.Minute)
			previous = pr
			rep.Set(func(p *proto.Progress) { *p = pr })
		}
		if time.Now().After(deadline) {
			return "", fmt.Errorf("keine Rückmeldung vom Rettungssystem, ISO, DHCP und Serverzugriff prüfen")
		}
	}
	rep.Set(func(p *proto.Progress) {
		p.Percent = 98
		p.Message = "Entferne Rettungsmedium und registriere Clusterrolle"
	})
	rep.Log("Image geschrieben, prüfe Abschaltung und registriere Clusterrolle")
	desc, err := build.Finish(ctx)
	complete = err == nil
	return desc, err
}
