package vmware

import (
	"bytes"
	"compress/zlib"
	"crypto/rand"
	"encoding/binary"
	"errors"
	"io"
	"testing"
)

// streamVMDK builds a stream-optimized VMDK of disk; grains of zeros are
// left out like ESXi does.
func streamVMDK(disk []byte, grainSectors int) []byte {
	le := binary.LittleEndian
	var b bytes.Buffer
	h := make([]byte, sector)
	copy(h, "KDMV")
	le.PutUint32(h[4:], 3)
	le.PutUint32(h[8:], 1|1<<16|1<<17)
	le.PutUint64(h[12:], uint64((len(disk)+sector-1)/sector))
	le.PutUint64(h[20:], uint64(grainSectors))
	le.PutUint64(h[64:], 2) // overhead: header plus a descriptor sector
	le.PutUint16(h[77:], 1)
	b.Write(h)
	b.Write(make([]byte, sector))
	pad := func() { b.Write(make([]byte, (sector-b.Len()%sector)%sector)) }
	meta := func(typ uint32, sectors int) {
		m := make([]byte, sector)
		le.PutUint64(m, uint64(sectors))
		le.PutUint32(m[12:], typ)
		b.Write(m)
		b.Write(bytes.Repeat([]byte{0xee}, sectors*sector))
	}
	gs := grainSectors * sector
	for off := 0; off < len(disk); off += gs {
		g := disk[off:min(off+gs, len(disk))]
		if bytes.Count(g, []byte{0}) == len(g) {
			continue
		}
		var z bytes.Buffer
		w := zlib.NewWriter(&z)
		w.Write(g)
		w.Close()
		m := make([]byte, 12)
		le.PutUint64(m, uint64(off/sector))
		le.PutUint32(m[8:], uint32(z.Len()))
		b.Write(m)
		b.Write(z.Bytes())
		pad()
		if off == 2*gs {
			meta(1, 4) // a grain table in between
		}
	}
	meta(2, 1)
	meta(3, 1)
	meta(0, 0)
	return b.Bytes()
}

// flaky breaks the connection after n bytes.
type flaky struct {
	r io.Reader
	n int
}

func (f *flaky) Read(p []byte) (int, error) {
	if f.n <= 0 {
		return 0, errors.New("Verbindung getrennt")
	}
	if len(p) > f.n {
		p = p[:f.n]
	}
	k, err := f.r.Read(p)
	f.n -= k
	return k, err
}

func TestExportReader(t *testing.T) {
	timeSleep = func(int) {}
	disk := make([]byte, 3<<20+5000) // last grain shorter
	rand.Read(disk[:200000])
	rand.Read(disk[1<<20 : 1<<20+70000])
	rand.Read(disk[3<<20:])
	vmdk := streamVMDK(disk, 128)

	for _, breakAt := range []int{0, 30000, len(vmdk) / 2} {
		opens := 0
		r := &exportReader{size: int64(len(disk)), open: func() (io.ReadCloser, error) {
			opens++
			var rd io.Reader = bytes.NewReader(vmdk)
			if opens == 1 && breakAt > 0 {
				rd = &flaky{r: rd, n: breakAt}
			}
			return io.NopCloser(rd), nil
		}}
		var got []byte
		buf := make([]byte, 1<<20)
		for off := int64(0); off < r.Size(); off += int64(len(buf)) {
			b := buf[:min(int64(len(buf)), r.Size()-off)]
			if n, err := r.ReadAt(b, off); n != len(b) || err != nil {
				t.Fatalf("Abbruch bei %d: ReadAt %d: %d %v", breakAt, off, n, err)
			}
			got = append(got, b...)
		}
		if !bytes.Equal(got, disk) {
			t.Fatalf("Abbruch bei %d: Inhalt weicht ab", breakAt)
		}
		if want := 1 + min(breakAt, 1); opens != want {
			t.Errorf("Abbruch bei %d: %d Anfragen, erwartet %d", breakAt, opens, want)
		}
		if _, err := r.ReadAt(buf[:10], 0); err == nil {
			t.Error("Rücksprung muss scheitern")
		}
	}
}
