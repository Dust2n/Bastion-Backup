package fsx

import (
	"bytes"
	"crypto/rand"
	"os"
	"path/filepath"
	"testing"

	"bastion/internal/repo"
)

// A restored disk image keeps its exact content and size; zero blocks,
// including a zero tail, become holes.
func TestPlainWriterSparse(t *testing.T) {
	data := make([]byte, 5*sparseBlock+1234)
	rand.Read(data[sparseBlock : 2*sparseBlock])       // block 1 data, blocks 2-3 zero
	rand.Read(data[4*sparseBlock : 4*sparseBlock+100]) // block 4 partly data, short zero tail
	for _, c := range []struct {
		name string
		data []byte
	}{
		{"mixed", data},
		{"zero-tail", data[:4*sparseBlock]},
		{"all-zero", make([]byte, 3*sparseBlock)},
		{"empty", nil},
	} {
		t.Run(c.name, func(t *testing.T) {
			dir := t.TempDir()
			w := NewPlainWriter(dir)
			if err := w.Write(&repo.Node{Path: "disks/a.raw", Type: repo.TypeFile}, bytes.NewReader(c.data)); err != nil {
				t.Fatal(err)
			}
			got, err := os.ReadFile(filepath.Join(dir, "disks", "a.raw"))
			if err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(got, c.data) {
				t.Fatalf("Inhalt weicht ab: %d statt %d Bytes", len(got), len(c.data))
			}
		})
	}
}
