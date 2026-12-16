package agent

import (
	"context"
	"fmt"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"bastion/internal/layout"
	"bastion/internal/platform"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

// importImage reads disk images converted from another backup product
// (Acronis .tibx → VHDX) and stores them as an image backup of the machine
// they came from. The server takes the owner and time from the job.
func (a *Agent) importImage(ctx context.Context, rep *reporter, p proto.ImportParams) proto.JobResult {
	if runtime.GOOS != "windows" {
		return proto.JobResult{Message: "der Import von VHDX-Images ist nur mit einem Windows-Agent möglich"}
	}
	var im *platform.Imported
	var err error
	if p.Archive != "" {
		which := "neuestes Backup"
		if p.BackupID != "" {
			which = "Backup " + p.BackupID
		}
		rep.Log("Öffne das Acronis-Archiv %s über den Acronis-Agent (%s, schreibgeschützt)", p.Archive, which)
		im, err = platform.MountAcronis(platform.AcronisArchive{Path: p.Archive, User: p.ShareUser, Password: p.SharePassword,
			ArchivePassword: p.ArchivePassword, BackupID: p.BackupID})
	} else {
		names := make([]string, len(p.Files))
		for i, f := range p.Files {
			names[i] = filepath.Base(f)
		}
		rep.Log("Binde %s schreibgeschützt ein", strings.Join(names, ", "))
		im, err = platform.AttachImages(p.Files)
	}
	if err != nil {
		return proto.JobResult{Message: err.Error()}
	}
	if !im.Time.IsZero() {
		rep.Log("Backup vom %s", im.Time.Format("02.01.2006 15:04"))
	}
	defer func() {
		im.Detach()
		rep.Log("Images wieder getrennt")
	}()
	for _, w := range im.Warnings {
		rep.Log("Hinweis: %s", w)
	}
	if im.Hostname != "" || im.OSVersion != "" {
		rep.Log("Im Image: %s, %s", orDash(im.Hostname), orDash(im.OSVersion))
	}
	for _, d := range im.Layout.Disks {
		rep.Log("Datenträger %d (%s): %s, %s, %d Partitionen", d.Number, d.Model, strings.ToUpper(d.Style), layout.Human(d.Size), len(d.Partitions))
	}
	for _, v := range im.Volumes {
		rep.Log("Volume %s (%s, %s belegt) eingebunden als %s", v.Key, v.Label, layout.Human(v.Used), v.Source)
	}

	when := time.Unix(p.Time, 0).UTC()
	if p.Time == 0 {
		when = im.Time.UTC() // the server takes it only without a time of its own
	}
	snap := &repo.Snapshot{
		ID: newSnapshotID(), AgentID: p.TargetAgent, Hostname: im.Hostname, OS: "windows", Kind: "image",
		Time: when, Layout: im.Layout, OSVersion: im.OSVersion, Imported: p.Source,
		Warnings: append([]string(nil), im.Warnings...),
	}
	return a.storeVolumes(ctx, rep, &backupRun{a: a, rep: rep, imported: true}, snap, im.Volumes, proto.BackupParams{Kind: "image"}, nil)
}

func orDash(s string) string {
	if s == "" {
		return "–"
	}
	return s
}

// scanAcronis searches an Acronis backup location for archives; the
// catalog goes back to the server with the result.
func (a *Agent) scanAcronis(ctx context.Context, rep *reporter, p proto.AcronisScanParams) proto.JobResult {
	rep.Log("Durchsuche %s mit allen Unterordnern nach Acronis-Archiven", p.Path)
	cat, err := platform.ScanAcronis(ctx, platform.AcronisArchive{Path: p.Path, User: p.ShareUser, Password: p.SharePassword, ArchivePassword: p.ArchivePassword},
		func(f string, args ...any) { rep.Log(f, args...) })
	if err != nil {
		return proto.JobResult{Message: err.Error()}
	}
	backups, broken := 0, 0
	for _, ar := range cat.Archives {
		backups += len(ar.Backups)
		if ar.Error != "" {
			broken++
		}
	}
	msg := fmt.Sprintf("%d Archive mit %d Backups gefunden", len(cat.Archives), backups)
	if broken > 0 {
		msg += fmt.Sprintf(", %d nicht lesbar", broken)
	}
	for _, e := range cat.Errors {
		rep.Log("Nicht lesbar: %s", e)
	}
	return proto.JobResult{Success: true, Message: msg, Catalog: cat}
}
