package fsx

import (
	"path"
	"strings"

	"bastion/internal/repo"
)

// dirTimes sets the timestamps of restored directories as soon as they are
// complete, instead of all of them after the last file. Trees are written
// depth first (a directory, then its content), so a directory is complete
// when a path outside of it comes. A second pass over hundreds of thousands
// of directories at the end took minutes on a hard disk, without progress;
// now the directory is still in the file system cache when it is set.
// Content written later into a completed directory (hard links deferred to
// the end) changes its time again; such directories are set again by finish.
type dirTimes struct {
	open   []openDir
	closed map[string]*repo.Node
	redo   map[string]*repo.Node
}

type openDir struct {
	rel string
	n   *repo.Node
}

func under(p, dir string) bool {
	return dir == "" || p == dir || strings.HasPrefix(p, dir+"/")
}

// visit is called for every node before it is written.
func (d *dirTimes) visit(rel string, set func(*repo.Node)) {
	for len(d.open) > 0 {
		top := d.open[len(d.open)-1]
		if under(rel, top.rel) {
			break
		}
		d.open = d.open[:len(d.open)-1]
		set(top.n)
		if d.closed == nil {
			d.closed = map[string]*repo.Node{}
		}
		d.closed[top.rel] = top.n
	}
	parent := path.Dir(rel)
	if parent == "." {
		parent = ""
	}
	if n, ok := d.closed[parent]; ok {
		if d.redo == nil {
			d.redo = map[string]*repo.Node{}
		}
		d.redo[parent] = n
	}
}

// push registers a directory written just now.
func (d *dirTimes) push(rel string, n *repo.Node) {
	d.open = append(d.open, openDir{rel, n})
}

// finish sets the directories still open and those changed after they were
// set.
func (d *dirTimes) finish(set func(*repo.Node)) {
	for i := len(d.open) - 1; i >= 0; i-- {
		set(d.open[i].n)
	}
	for _, n := range d.redo {
		set(n)
	}
	*d = dirTimes{}
}
