//go:build windows

package rescue

import (
	"fmt"
	"os"

	"golang.org/x/sys/windows"
)

type winRaw struct {
	f      *os.File
	number int
}

// openRaw removes the partitions of the disk and takes it offline, so that
// Windows does not mount the volumes while their sectors are written.
func openRaw(t *TargetDisk) (rawTarget, error) {
	if err := diskpart(fmt.Sprintf("select disk %d\nonline disk noerr\nattributes disk clear readonly noerr\nclean\noffline disk noerr\nexit\n", t.Number)); err != nil {
		return nil, err
	}
	p, _ := windows.UTF16PtrFromString(t.Path)
	h, err := windows.CreateFile(p, windows.GENERIC_READ|windows.GENERIC_WRITE, windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE,
		nil, windows.OPEN_EXISTING, windows.FILE_FLAG_WRITE_THROUGH, 0)
	if err != nil {
		return nil, err
	}
	return &winRaw{f: os.NewFile(uintptr(h), t.Path), number: t.Number}, nil
}

func (r *winRaw) WriteAt(p []byte, off int64) (int, error) { return r.f.WriteAt(p, off) }
func (r *winRaw) Zero(off, n int64) error                  { return zeroWriter(r.f, off, n) }
func (r *winRaw) Finish() error                            { return windows.FlushFileBuffers(windows.Handle(r.f.Fd())) }
func (r *winRaw) Close() error {
	err := r.f.Close()
	diskpart(fmt.Sprintf("select disk %d\nonline disk noerr\nexit\n", r.number))
	return err
}
