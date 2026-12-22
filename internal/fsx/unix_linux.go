//go:build linux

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

	"golang.org/x/sys/unix"

	"bastion/internal/repo"
)

// EnablePrivileges is a no-op on Linux (the agent runs as root).
func EnablePrivileges() {}

func nodeFromStat(st *unix.Stat_t, n *repo.Node) {
	n.Mode = st.Mode & 07777
	n.UID = st.Uid
	n.GID = st.Gid
	n.Size = st.Size
	n.Mtime = st.Mtim.Nano()
	n.Atime = st.Atim.Nano()
	n.Ctime = st.Ctim.Nano()
	n.FileID = fmt.Sprintf("%x:%x", st.Dev, st.Ino)
}

func readXattrs(p string) map[string][]byte {
	sz, err := unix.Llistxattr(p, nil)
	if err != nil || sz <= 0 {
		return nil
	}
	buf := make([]byte, sz)
	sz, err = unix.Llistxattr(p, buf)
	if err != nil {
		return nil
	}
	out := map[string][]byte{}
	for _, name := range bytes.Split(buf[:sz], []byte{0}) {
		if len(name) == 0 {
			continue
		}
		vs, err := unix.Lgetxattr(p, string(name), nil)
		if err != nil || vs < 0 {
			continue
		}
		v := make([]byte, vs)
		vs, err = unix.Lgetxattr(p, string(name), v)
		if err != nil {
			continue
		}
		out[string(name)] = v[:vs]
	}
	if len(out) == 0 {
		return nil
	}
	return out
}

// Walk reads the tree below root without crossing into other file systems.
func Walk(root string, opt WalkOptions, fn func(*Entry) error) error {
	if opt.Error == nil {
		opt.Error = func(string, error) {}
	}
	var st unix.Stat_t
	if err := unix.Lstat(root, &st); err != nil {
		return fmt.Errorf("Quelle %s nicht lesbar: %w", root, err)
	}
	n := &repo.Node{Path: "", Type: repo.TypeDir}
	nodeFromStat(&st, n)
	n.Size = 0
	n.Xattrs = readXattrs(root)
	if err := fn(&Entry{Node: n}); err != nil {
		return err
	}
	links := map[string]string{}
	return walkDir(root, "", st.Dev, links, opt, fn)
}

func walkDir(abs, rel string, dev uint64, links map[string]string, opt WalkOptions, fn func(*Entry) error) error {
	entries, err := os.ReadDir(abs)
	if err != nil {
		opt.Error(rel, err)
		return nil
	}
	for _, e := range entries {
		childRel := e.Name()
		if rel != "" {
			childRel = rel + "/" + e.Name()
		}
		if Excluded(childRel, opt.Excludes, false) {
			continue
		}
		p := filepath.Join(abs, e.Name())
		var st unix.Stat_t
		if err := unix.Lstat(p, &st); err != nil {
			opt.Error(childRel, err)
			continue
		}
		n := &repo.Node{Path: childRel}
		nodeFromStat(&st, n)
		n.Xattrs = readXattrs(p)
		var open func() (io.ReadCloser, error)
		switch st.Mode & unix.S_IFMT {
		case unix.S_IFDIR:
			n.Type = repo.TypeDir
			n.Size = 0
		case unix.S_IFREG:
			n.Type = repo.TypeFile
			if st.Nlink > 1 {
				if first, ok := links[n.FileID]; ok {
					n.Type = repo.TypeHardlink
					n.Link = first
					n.Size = 0
					if err := fn(&Entry{Node: n}); err != nil {
						return err
					}
					continue
				}
				links[n.FileID] = childRel
			}
			open = func() (io.ReadCloser, error) {
				return os.OpenFile(p, os.O_RDONLY|unix.O_NOFOLLOW|unix.O_NOATIME, 0)
			}
		case unix.S_IFLNK:
			n.Type = repo.TypeSymlink
			n.Link, err = os.Readlink(p)
			if err != nil {
				opt.Error(childRel, err)
				continue
			}
			n.Size = 0
		case unix.S_IFCHR:
			n.Type, n.Rdev, n.Size = repo.TypeChar, st.Rdev, 0
		case unix.S_IFBLK:
			n.Type, n.Rdev, n.Size = repo.TypeBlock, st.Rdev, 0
		case unix.S_IFIFO:
			n.Type, n.Size = repo.TypeFifo, 0
		case unix.S_IFSOCK:
			continue // sockets are recreated by their programs
		}
		if err := fn(&Entry{Node: n, Open: open}); err != nil {
			return err
		}
		if n.Type == repo.TypeDir && st.Dev == dev {
			if err := walkDir(p, childRel, dev, links, opt, fn); err != nil {
				return err
			}
		}
	}
	return nil
}

// Writer restores nodes below Root.
type Writer struct {
	Root          string
	Overwrite     string // always (default) | never | rename
	DelayLocked   bool   // unused on Linux: files are replaced atomically
	PendingReboot bool
	// Restricted is set for a restore into another folder: the backup may
	// come from another machine, so nothing in it may grant rights here.
	// Set-ID bits, device files, security attributes (capabilities) and the
	// owner and mode of the target folder itself are left out.
	Restricted bool
	dt         dirTimes
	guard      pathGuard
	parent     *dirHandle // folder of the last node: most nodes share it
}

func NewWriter(root string) *Writer { return &Writer{Root: root} }

// dirHandle is an open folder below the root. Names are resolved relative
// to it, so nobody can redirect a restore by exchanging a folder for a
// link, neither before nor during the restore.
type dirHandle struct {
	fd  int
	rel string
}

func (d *dirHandle) join(name string) string { return fmt.Sprintf("/proc/self/fd/%d/%s", d.fd, name) }
func (d *dirHandle) close()                  { unix.Close(d.fd) }

const dirFlags = unix.O_PATH | unix.O_DIRECTORY | unix.O_CLOEXEC

// openDir opens the folder rel below the root without following links and
// creates missing folders.
func (w *Writer) openDir(rel string) (*dirHandle, error) {
	fd, err := unix.Open(w.Root, dirFlags, 0) // the root is the administrator's choice
	if err != nil {
		return nil, fmt.Errorf("Zielordner %s: %w", w.Root, err)
	}
	if rel == "" {
		return &dirHandle{fd: fd}, nil
	}
	for _, name := range strings.Split(rel, "/") {
		next, err := unix.Openat(fd, name, dirFlags|unix.O_NOFOLLOW, 0)
		if errors.Is(err, unix.ENOENT) {
			if err = unix.Mkdirat(fd, name, 0o755); err == nil || errors.Is(err, unix.EEXIST) {
				next, err = unix.Openat(fd, name, dirFlags|unix.O_NOFOLLOW, 0)
			}
		}
		unix.Close(fd)
		if errors.Is(err, unix.ENOTDIR) || errors.Is(err, unix.ELOOP) {
			return nil, fmt.Errorf("%q: %s ist im Zielordner kein Ordner, sondern z. B. eine Verknüpfung", rel, name)
		}
		if err != nil {
			return nil, fmt.Errorf("%s: %w", rel, err)
		}
		fd = next
	}
	return &dirHandle{fd: fd, rel: rel}, nil
}

// folderOf returns the open folder a node lies in.
func (w *Writer) folderOf(n *repo.Node) (*dirHandle, error) {
	rel := n.Dir()
	if w.parent != nil && w.parent.rel == rel {
		return w.parent, nil
	}
	d, err := w.openDir(rel)
	if err != nil {
		return nil, err
	}
	w.closeParent()
	w.parent = d
	return d, nil
}

func (w *Writer) closeParent() {
	if w.parent != nil {
		w.parent.close()
		w.parent = nil
	}
}

func (w *Writer) Write(n *repo.Node, content io.Reader) error {
	w.dt.visit(n.Path, setDir)
	if err := w.guard.check(n.Path); err != nil {
		return err
	}
	if n.Path == "" {
		if err := os.MkdirAll(w.Root, 0o700); err != nil {
			return err
		}
		if !w.Restricted && n.Type == repo.TypeDir {
			w.meta(filepath.Join(w.Root, "."), n, false)
			c := *n
			c.Path = w.Root
			w.dt.push(n.Path, &c)
		}
		return nil
	}
	dir, err := w.folderOf(n)
	if err != nil {
		return err
	}
	p := dir.join(n.Name())
	switch n.Type {
	case repo.TypeDir:
		if err := os.Mkdir(p, 0o700); err != nil {
			if !errors.Is(err, os.ErrExist) {
				return err
			}
			if st, err := os.Lstat(p); err != nil {
				return err
			} else if !st.IsDir() {
				return fmt.Errorf("%q: im Zielordner liegt dort bereits eine Datei oder Verknüpfung", n.Path)
			}
		}
		w.meta(p, n, false)
		c := *n
		c.Path = filepath.Join(w.Root, filepath.FromSlash(n.Path))
		w.dt.push(n.Path, &c)
		return nil
	case repo.TypeFile:
		if _, err := os.Lstat(p); err == nil {
			switch w.Overwrite {
			case "never":
				return nil
			case "rename":
				ext := filepath.Ext(p)
				p = strings.TrimSuffix(p, ext) + ".restored-" + time.Now().Format("20060102-150405") + ext
			}
		}
		tmp := p + ".bastion-tmp"
		os.Remove(tmp) // left over from an interrupted restore
		f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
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
		w.meta(p, n, true)
	case repo.TypeSymlink:
		os.Remove(p)
		w.guard.addLink(n.Path)
		if err := os.Symlink(n.Link, p); err != nil {
			return err
		}
		w.meta(p, n, true)
	case repo.TypeHardlink:
		if err := w.guard.check(n.Link); err != nil {
			return err
		}
		first := &repo.Node{Path: n.Link}
		from, err := w.openDir(first.Dir())
		if err != nil {
			return err
		}
		defer from.close()
		os.Remove(p)
		return os.Link(from.join(first.Name()), p)
	case repo.TypeChar, repo.TypeBlock, repo.TypeFifo:
		if w.Restricted && n.Type != repo.TypeFifo {
			return errors.New("Gerätedatei, in einem anderen Zielordner nicht wiederhergestellt")
		}
		os.Remove(p)
		mode := uint32(0o600)
		switch n.Type {
		case repo.TypeChar:
			mode |= unix.S_IFCHR
		case repo.TypeBlock:
			mode |= unix.S_IFBLK
		default:
			mode |= unix.S_IFIFO
		}
		if err := unix.Mknod(p, mode, int(n.Rdev)); err != nil {
			return err
		}
		w.meta(p, n, true)
	}
	return nil
}

func (w *Writer) meta(p string, n *repo.Node, times bool) {
	unix.Lchown(p, int(n.UID), int(n.GID))
	if n.Type != repo.TypeSymlink {
		mode := n.Mode & 07777
		if w.Restricted {
			mode &^= unix.S_ISUID | unix.S_ISGID
		}
		chmod(p, mode) // after chown, which clears setuid bits
	}
	for k, v := range n.Xattrs {
		if w.Restricted && strings.HasPrefix(k, "security.") {
			continue
		}
		unix.Lsetxattr(p, k, v, 0)
	}
	if times {
		setTimes(p, n)
	}
}

// chmod sets the mode of p itself; unlike chmod(2) it never follows a link.
func chmod(p string, mode uint32) {
	fd, err := unix.Open(p, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return
	}
	defer unix.Close(fd)
	var st unix.Stat_t
	if unix.Fstat(fd, &st) != nil || st.Mode&unix.S_IFMT == unix.S_IFLNK {
		return
	}
	unix.Chmod(fmt.Sprintf("/proc/self/fd/%d", fd), mode)
}

func setTimes(p string, n *repo.Node) {
	ts := []unix.Timespec{unix.NsecToTimespec(n.Atime), unix.NsecToTimespec(n.Mtime)}
	unix.UtimesNanoAt(unix.AT_FDCWD, p, ts, unix.AT_SYMLINK_NOFOLLOW)
}

func (w *Writer) Finish() error {
	w.closeParent()
	w.dt.finish(setDir)
	return nil
}

// setDir sets the timestamps of a restored directory (Path is absolute).
func setDir(d *repo.Node) { setTimes(d.Path, d) }

// setSparse: Linux file systems leave skipped ranges as holes on their own.
func setSparse(*os.File) bool { return true }
