package agent

import (
	"context"
	"errors"
	"fmt"
	"log"
	"os"
	"path/filepath"
	"runtime"
	"time"

	"bastion/internal/bundle"
	"bastion/internal/fsx"
	"bastion/internal/layout"
	"bastion/internal/proto"
)

// BackupToFile backs this machine up into an export file in folder, without
// a server: the whole system, or only paths. The server imports the file.
func BackupToFile(ctx context.Context, folder, pass string, paths []string, logger *log.Logger, progress func(proto.Progress)) (string, error) {
	folder, err := filepath.Abs(folder)
	if err != nil {
		return "", err
	}
	if st, err := os.Stat(folder); err != nil || !st.IsDir() {
		return "", fmt.Errorf("Zielordner %s ist nicht vorhanden", folder)
	}
	fsx.EnablePrivileges()
	host, _ := os.Hostname()
	info := bundle.Info{SnapshotID: newSnapshotID(), Hostname: host, OS: runtime.GOOS, Kind: "image", Time: time.Now().UTC()}
	if len(paths) > 0 {
		info.Kind = "files"
	}
	file := filepath.Join(folder, info.FileName())
	part := file + ".teil"
	f, err := os.OpenFile(part, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		return "", err
	}
	err = func() error {
		w, err := bundle.NewWriter(f, pass, info)
		if err != nil {
			return err
		}
		ctx, cancel := context.WithCancel(ctx)
		defer cancel()
		a := &Agent{cfg: &Config{}, c: w.Client(progress), log: logger, snapID: info.SnapshotID}
		rep := &reporter{a: a, cancel: cancel}
		go rep.loop(ctx)
		res := a.backup(ctx, rep, proto.BackupParams{Kind: info.Kind, Paths: paths, UseSnapshot: true, ExcludePaths: []string{part}})
		if !res.Success {
			return errors.New(res.Message)
		}
		logger.Print(res.Message)
		return f.Sync()
	}()
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err == nil {
		err = os.Rename(part, file)
	}
	if err != nil {
		os.Remove(part)
		return "", err
	}
	return file, nil
}

// CheckFile reads an export file completely.
func CheckFile(path, pass string, progress func(done, total int)) (string, error) {
	r, err := bundle.Open(path, pass)
	if err != nil {
		return "", err
	}
	defer r.Close()
	if err := r.Verify(progress); err != nil {
		return "", err
	}
	in := bundle.InfoOf(r.Snapshot)
	in.Volume = r.Info.Volume
	return fmt.Sprintf("%s vom %s (%s)", in.Name(), in.Time.Local().Format("02.01.2006 15:04"), layout.Human(in.Bytes)), nil
}
