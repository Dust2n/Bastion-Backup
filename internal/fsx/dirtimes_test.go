package fsx

import (
	"reflect"
	"testing"

	"bastion/internal/repo"
)

func TestDirTimes(t *testing.T) {
	var d dirTimes
	var set []string
	rec := func(n *repo.Node) { set = append(set, n.Path) }
	write := func(rel string, dir bool) {
		d.visit(rel, rec)
		if dir {
			d.push(rel, &repo.Node{Path: "/" + rel})
		}
	}
	write("", true)
	write("a", true)
	write("a/b", true)
	write("a/b/f", false)
	write("a/c", false) // b is complete
	write("ab", true)   // a is complete ("ab" is not below "a")
	write("ab/x", false)
	if want := []string{"/a/b", "/a"}; !reflect.DeepEqual(set, want) {
		t.Fatalf("während des Schreibens: %v, erwartet %v", set, want)
	}
	set = nil
	write("a/late", false) // deferred hard link into a completed directory
	d.finish(rec)
	if want := []string{"/ab", "/", "/a"}; !reflect.DeepEqual(set, want) {
		t.Fatalf("danach: %v, erwartet %v", set, want)
	}
}
