package agent

import (
	"bytes"
	"crypto/rand"
	"testing"
)

type recWriter struct {
	b      []byte
	writes int
}

func (w *recWriter) WriteAt(p []byte, off int64) (int, error) {
	if need := int(off) + len(p); need > len(w.b) {
		w.b = append(w.b, make([]byte, need-len(w.b))...)
	}
	w.writes++
	return copy(w.b[off:], p), nil
}

// Zero blocks are skipped on a zero-filled disk and written otherwise; the
// content is the same either way.
func TestCopyBlocks(t *testing.T) {
	data := make([]byte, 4*vmBlockSize+4096)
	rand.Read(data[vmBlockSize : vmBlockSize+10])
	rand.Read(data[4*vmBlockSize:])
	for _, skip := range []bool{true, false} {
		w := &recWriter{b: make([]byte, len(data))}
		n, err := copyBlocks(w, bytes.NewReader(data), skip)
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(w.b, data) {
			t.Fatalf("skip=%v: Inhalt weicht ab", skip)
		}
		wantWrites, wantN := 5, int64(len(data))
		if skip {
			wantWrites, wantN = 2, vmBlockSize+4096
		}
		if w.writes != wantWrites || n != wantN {
			t.Errorf("skip=%v: %d Schreibvorgänge, %d Bytes; erwartet %d, %d", skip, w.writes, n, wantWrites, wantN)
		}
	}
}
