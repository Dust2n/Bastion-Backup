package fsx

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"

	"bastion/internal/repo"
)

// PlainWriter restores folders and regular files whose content is plain
// data, on every platform. It is used for backups that do not come from a
// file system, such as the virtual disks of a Hyper-V backup: there are no
// ACLs, links or Windows backup streams to restore.
type PlainWriter struct {
	Root      string
	Overwrite string // always (default) | never | rename
	guard     pathGuard
	dirs      []*repo.Node
}

func NewPlainWriter(root string) *PlainWriter { return &PlainWriter{Root: root} }

func (w *PlainWriter) Write(n *repo.Node, content io.Reader) error {
	if err := w.guard.check(n.Path); err != nil {
		return err
	}
	p := filepath.Join(w.Root, filepath.FromSlash(n.Path))
	switch n.Type {
	case repo.TypeDir:
		if err := os.MkdirAll(p, 0o755); err != nil {
			return err
		}
		c := *n
		c.Path = p
		w.dirs = append(w.dirs, &c)
		return nil
	case repo.TypeFile:
	default:
		return fmt.Errorf("%s: Typ %q wird hier nicht unterstützt", n.Path, n.Type)
	}
	if _, err := os.Lstat(p); err == nil {
		switch w.Overwrite {
		case "never":
			if content != nil {
				io.Copy(io.Discard, content)
			}
			return nil
		case "rename":
			ext := filepath.Ext(p)
			p = strings.TrimSuffix(p, ext) + ".restored-" + time.Now().Format("20060102-150405") + ext
		}
	}
	if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
		return err
	}
	tmp := p + ".bastion-tmp"
	f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	if content != nil {
		if _, err := io.Copy(f, content); err != nil {
			f.Close()
			os.Remove(tmp)
			return fmt.Errorf("%s: %w", n.Path, err)
		}
	}
	if err := f.Close(); err != nil {
		os.Remove(tmp)
		return err
	}
	if err := os.Rename(tmp, p); err != nil {
		os.Remove(tmp)
		return err
	}
	if n.Mtime != 0 {
		t := time.Unix(0, n.Mtime)
		os.Chtimes(p, t, t)
	}
	return nil
}

// Finish sets the folder times last (writing files changes them).
func (w *PlainWriter) Finish() error {
	var errs []error
	for i := len(w.dirs) - 1; i >= 0; i-- {
		if d := w.dirs[i]; d.Mtime != 0 {
			t := time.Unix(0, d.Mtime)
			if err := os.Chtimes(d.Path, t, t); err != nil {
				errs = append(errs, err)
			}
		}
	}
	return errors.Join(errs...)
}
