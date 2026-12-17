package vmware

import (
	"bufio"
	"bytes"
	"compress/flate"
	"compress/zlib"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
)

// A disk exported over NFC comes as a stream-optimized VMDK: a header,
// then the grains in use, each compressed on its own and tagged with its
// position, then metadata and an end-of-stream marker. Areas without a
// grain are zeros.

const sector = 512

type grain struct {
	start int64 // byte offset in the disk
	data  []byte
}

type grainStream struct {
	r         *bufio.Reader
	grainSize int64 // bytes
	capacity  int64 // bytes
	next      int64 // the next grain must not start before this
	zr        io.ReadCloser
}

func newGrainStream(r io.Reader) (*grainStream, error) {
	br := bufio.NewReaderSize(r, 1<<20)
	h := make([]byte, sector)
	if _, err := io.ReadFull(br, h); err != nil {
		return nil, fmt.Errorf("VMDK-Kopf: %w", err)
	}
	le := binary.LittleEndian
	if string(h[0:4]) != "KDMV" {
		return nil, errors.New("kein VMDK im Export (Kennung fehlt)")
	}
	flags := le.Uint32(h[8:])
	g := &grainStream{r: br, capacity: int64(le.Uint64(h[12:])) * sector, grainSize: int64(le.Uint64(h[20:])) * sector}
	overhead := int64(le.Uint64(h[64:])) * sector
	if flags&(1<<16) == 0 || flags&(1<<17) == 0 || le.Uint16(h[77:]) != 1 {
		return nil, fmt.Errorf("VMDK ist nicht stream-optimiert (Flags %#x)", flags)
	}
	if g.grainSize <= 0 || g.grainSize > 16<<20 || overhead < sector {
		return nil, fmt.Errorf("VMDK-Kopf ungültig (Grain %d, Kopf %d)", g.grainSize, overhead)
	}
	if _, err := io.CopyN(io.Discard, br, overhead-sector); err != nil {
		return nil, fmt.Errorf("VMDK-Kopf: %w", err)
	}
	return g, nil
}

// read returns the next grain, or io.EOF at the end of the stream. Grains
// ending at or before skipTo are passed over without decompressing them.
func (g *grainStream) read(skipTo int64) (*grain, error) {
	le := binary.LittleEndian
	var m [16]byte
	for {
		if _, err := io.ReadFull(g.r, m[:12]); err != nil {
			return nil, unexpected(err)
		}
		val, size := le.Uint64(m[0:]), int64(le.Uint32(m[8:]))
		if size == 0 { // metadata marker: type, padding, val sectors of data
			if _, err := io.ReadFull(g.r, m[12:16]); err != nil {
				return nil, unexpected(err)
			}
			if _, err := io.CopyN(io.Discard, g.r, sector-16); err != nil {
				return nil, unexpected(err)
			}
			if le.Uint32(m[12:]) == 0 { // end of stream
				return nil, io.EOF
			}
			if _, err := io.CopyN(io.Discard, g.r, int64(val)*sector); err != nil {
				return nil, unexpected(err)
			}
			continue
		}
		start := int64(val) * sector
		if start < g.next || start >= g.capacity {
			return nil, fmt.Errorf("VMDK-Export: Block bei %d außerhalb der Reihenfolge", start)
		}
		pad := (sector - (12+size)%sector) % sector
		if start+g.grainSize <= skipTo {
			if _, err := io.CopyN(io.Discard, g.r, size+pad); err != nil {
				return nil, unexpected(err)
			}
			g.next = start + g.grainSize
			continue
		}
		comp := make([]byte, size)
		if _, err := io.ReadFull(g.r, comp); err != nil {
			return nil, unexpected(err)
		}
		if _, err := io.CopyN(io.Discard, g.r, pad); err != nil {
			return nil, unexpected(err)
		}
		data, err := g.inflate(comp, min(g.grainSize, g.capacity-start))
		if err != nil {
			return nil, fmt.Errorf("VMDK-Export: Block bei %d: %w", start, err)
		}
		g.next = start + g.grainSize
		return &grain{start: start, data: data}, nil
	}
}

func (g *grainStream) inflate(comp []byte, max int64) ([]byte, error) {
	var zr io.ReadCloser
	var err error
	if g.zr != nil {
		err = g.zr.(zlib.Resetter).Reset(bytes.NewReader(comp), nil)
		zr = g.zr
	} else if zr, err = zlib.NewReader(bytes.NewReader(comp)); err == nil {
		g.zr = zr
	}
	if errors.Is(err, zlib.ErrHeader) {
		zr, err = flate.NewReader(bytes.NewReader(comp)), nil
	}
	if err != nil {
		return nil, err
	}
	out := make([]byte, max+1)
	n, err := io.ReadFull(zr, out)
	switch {
	case n > int(max):
		return nil, errors.New("Block größer als ein Grain")
	case err != nil && err != io.ErrUnexpectedEOF && err != io.EOF:
		return nil, err
	}
	return out[:n], nil
}

func unexpected(err error) error {
	if err == io.EOF {
		return io.ErrUnexpectedEOF
	}
	return err
}

// exportReader serves ReadAt in ascending order from the stream of an
// exported disk. After a broken connection it requests the disk again and
// passes over what was read already.
type exportReader struct {
	open func() (io.ReadCloser, error)
	size int64

	body io.ReadCloser
	gs   *grainStream
	cur  *grain
	done int64 // everything before done was handed out
	eos  bool
	read int64 // bytes received (compressed), for progress
}

func (r *exportReader) Size() int64 { return r.size }

func (r *exportReader) Close() error {
	if r.body != nil {
		r.body.Close()
		r.body = nil
	}
	return nil
}

type countingReader struct {
	r io.Reader
	n *int64
}

func (c countingReader) Read(p []byte) (int, error) {
	n, err := c.r.Read(p)
	*c.n += int64(n)
	return n, err
}

// advance loads the next grain into cur (nil at the end).
func (r *exportReader) advance() error {
	var lastErr error
	for attempt := 0; attempt < 4; attempt++ {
		if r.gs == nil {
			if attempt > 0 {
				timeSleep(attempt)
			}
			body, err := r.open()
			if err != nil {
				lastErr = err
				continue
			}
			gs, err := newGrainStream(countingReader{body, &r.read})
			if err != nil {
				body.Close()
				lastErr = err
				continue
			}
			r.body, r.gs = body, gs
		}
		g, err := r.gs.read(r.done)
		if err == io.EOF {
			r.cur, r.eos = nil, true
			return nil
		}
		if err == nil {
			r.cur = g
			return nil
		}
		lastErr = err
		r.Close()
		r.gs = nil
	}
	return fmt.Errorf("Export der Platte abgebrochen: %w", lastErr)
}

func (r *exportReader) ReadAt(p []byte, off int64) (int, error) {
	if off >= r.size {
		return 0, io.EOF
	}
	if off < r.done && (r.cur == nil || off < r.cur.start) {
		return 0, fmt.Errorf("Export: Rücksprung auf %d nicht möglich", off)
	}
	want := min(int64(len(p)), r.size-off)
	end := off + want
	clear(p[:want])
	for !r.eos {
		if r.cur == nil {
			if err := r.advance(); err != nil {
				return 0, err
			}
			continue
		}
		gs, ge := r.cur.start, r.cur.start+int64(len(r.cur.data))
		if gs >= end {
			break
		}
		if ge > off {
			copy(p[max(gs, off)-off:min(ge, end)-off], r.cur.data[max(gs, off)-gs:min(ge, end)-gs])
		}
		if ge > end {
			break
		}
		r.done, r.cur = ge, nil
	}
	r.done = max(r.done, end)
	if want < int64(len(p)) {
		return int(want), io.EOF
	}
	return int(want), nil
}
