package fsx

import (
	"bytes"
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
	if err := plainParents(w.Root, n.Path); err != nil {
		return err
	}
	p := filepath.Join(w.Root, filepath.FromSlash(n.Path))
	switch n.Type {
	case repo.TypeDir:
		if n.Path != "" && isLink(p) {
			return fmt.Errorf("%q: im Zielordner liegt dort eine Verknüpfung, übersprungen", n.Path)
		}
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
	os.Remove(tmp) // left over from an interrupted restore
	f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	if content != nil {
		if err := sparseCopy(f, content); err != nil {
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

// isLink reports a symlink or, on Windows, any other reparse point such as
// a junction.
func isLink(p string) bool {
	st, err := os.Lstat(p)
	return err == nil && st.Mode()&(os.ModeSymlink|os.ModeIrregular) != 0
}

// plainParents refuses to write through links that already exist in the
// target folder.
func plainParents(root, rel string) error {
	for i := 0; i < len(rel); i++ {
		if rel[i] == '/' && isLink(filepath.Join(root, filepath.FromSlash(rel[:i]))) {
			return fmt.Errorf("%q: %s ist im Zielordner eine Verknüpfung, übersprungen", rel, rel[:i])
		}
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

// sparseBlock is the unit in which sparseCopy looks for zeros. It matches
// the block size of the Hyper-V backup, so an unused block of a virtual
// disk is skipped as a whole.
const sparseBlock = 1 << 20

var zeroBlock = make([]byte, sparseBlock)

// sparseCopy writes content to f and leaves blocks of zeros as holes: a
// restored virtual disk of 100 GiB with 18 GiB in use then also occupies
// only about 18 GiB on the target. If the file system cannot make the file
// sparse, the zeros are written, as by io.Copy.
func sparseCopy(f *os.File, content io.Reader) error {
	if !setSparse(f) {
		_, err := io.Copy(f, content)
		return err
	}
	buf := make([]byte, sparseBlock)
	var size, hole int64 // hole: zeros not written yet at the end
	for {
		n, err := io.ReadFull(content, buf)
		if n > 0 {
			if bytes.Equal(buf[:n], zeroBlock[:n]) {
				hole += int64(n)
			} else {
				if hole > 0 {
					if _, err := f.Seek(hole, io.SeekCurrent); err != nil {
						return err
					}
					hole = 0
				}
				if _, err := f.Write(buf[:n]); err != nil {
					return err
				}
			}
			size += int64(n)
		}
		if err == io.EOF || err == io.ErrUnexpectedEOF {
			break
		}
		if err != nil {
			return err
		}
	}
	if hole > 0 {
		return f.Truncate(size)
	}
	return nil
}
