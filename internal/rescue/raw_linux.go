//go:build linux

package rescue

import (
	"bytes"
	"errors"
	"os"
	"unsafe"

	"golang.org/x/sys/unix"
)

type linuxRaw struct {
	f    *os.File
	path string
	mode int // zeroPunch, zeroDiscard or zeroWrite
	miss int // discards in a row that left data behind
	buf  []byte
}

const (
	zeroPunch   = iota // fallocate: discard with guaranteed zeros (WRITE ZEROES)
	zeroDiscard        // TRIM/UNMAP, then read back what is left
	zeroWrite          // write zeros
)

// openRaw opens the whole disk exclusively: it fails while a partition of
// it is mounted or in use.
func openRaw(t *TargetDisk) (rawTarget, error) {
	sh("vgchange", "-an")
	f, err := os.OpenFile(t.Path, os.O_RDWR|unix.O_EXCL, 0)
	if err != nil {
		return nil, err
	}
	return &linuxRaw{f: f, path: t.Path}, nil
}

func (r *linuxRaw) WriteAt(p []byte, off int64) (int, error) { return r.f.WriteAt(p, off) }

// Zero makes a range read as zeros without writing it where the disk
// allows: thin disks (VMs, SSDs) stay small and the copy is faster.
// fallocate guarantees the zeros, but needs WRITE ZEROES, which ATA disks
// lack; then the range is discarded (TRIM) and read back, and only data
// left behind is overwritten.
func (r *linuxRaw) Zero(off, n int64) error {
	if r.mode == zeroPunch {
		err := unix.Fallocate(int(r.f.Fd()), unix.FALLOC_FL_PUNCH_HOLE|unix.FALLOC_FL_KEEP_SIZE, off, n)
		if err == nil {
			return nil
		}
		if !unsupported(err) {
			return err
		}
		r.mode = zeroDiscard
	}
	if r.mode == zeroDiscard {
		rng := [2]uint64{uint64(off), uint64(n)}
		_, _, e := unix.Syscall(unix.SYS_IOCTL, r.f.Fd(), unix.BLKDISCARD, uintptr(unsafe.Pointer(&rng[0])))
		if e != 0 {
			if !unsupported(e) {
				return e
			}
			say("Datenträger kann Bereiche nicht verwerfen, schreibe Nullen")
			r.mode = zeroWrite
		} else {
			clean, err := r.readsZero(off, n)
			if err != nil {
				return err
			}
			if clean {
				r.miss = 0
				return nil
			}
			if r.miss++; r.miss >= 16 {
				say("Verworfene Bereiche enthalten noch Daten, schreibe Nullen")
				r.mode = zeroWrite
			}
		}
	}
	return zeroWriter(r.f, off, n)
}

func unsupported(err error) bool {
	return errors.Is(err, unix.EOPNOTSUPP) || errors.Is(err, unix.EINVAL) || errors.Is(err, unix.ENODEV) || errors.Is(err, unix.ENOTTY)
}

// readsZero reads the range back (BLKDISCARD drops it from the page cache).
func (r *linuxRaw) readsZero(off, n int64) (bool, error) {
	if r.buf == nil {
		r.buf = make([]byte, rawBlock)
	}
	for n > 0 {
		b := r.buf[:min(n, int64(len(r.buf)))]
		if _, err := r.f.ReadAt(b, off); err != nil {
			return false, err
		}
		if !bytes.Equal(b, zeros[:len(b)]) {
			return false, nil
		}
		off, n = off+int64(len(b)), n-int64(len(b))
	}
	return true, nil
}

func (r *linuxRaw) Finish() error {
	if err := r.f.Sync(); err != nil {
		return err
	}
	unix.IoctlSetInt(int(r.f.Fd()), unix.BLKRRPART, 0)
	return nil
}

func (r *linuxRaw) Close() error {
	gpt := hasGPT(r.f)
	err := r.f.Close()
	// a GPT copied onto a larger disk: move its backup copy to the end.
	// Only with a GPT: sgdisk would convert an MBR disk (generation 1).
	if err == nil && gpt {
		sh("sgdisk", "-e", r.path)
	}
	sh("partprobe", r.path)
	return err
}

// hasGPT looks for the GPT header signature in sector 1 (512 or 4096 bytes).
func hasGPT(f *os.File) bool {
	b := make([]byte, 8)
	for _, off := range []int64{512, 4096} {
		if _, err := f.ReadAt(b, off); err == nil && string(b) == "EFI PART" {
			return true
		}
	}
	return false
}
