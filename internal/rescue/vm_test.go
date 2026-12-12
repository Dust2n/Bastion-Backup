package rescue

import (
	"bytes"
	"crypto/rand"
	"strings"
	"testing"
)

type fakeRaw struct {
	b     []byte
	zeros [][2]int64
}

func (f *fakeRaw) WriteAt(p []byte, off int64) (int, error) { return copy(f.b[off:], p), nil }
func (f *fakeRaw) Zero(off, n int64) error {
	f.zeros = append(f.zeros, [2]int64{off, n})
	for i := off; i < off+n; i++ {
		f.b[i] = 0
	}
	return nil
}
func (f *fakeRaw) Finish() error { return nil }
func (f *fakeRaw) Close() error  { return nil }

// The disk gets the exact content, zero blocks are discarded instead of
// written, and old data behind the copy (a stale backup GPT) is cleared.
func TestCopyRaw(t *testing.T) {
	src := make([]byte, 3*rawBlock+512)
	rand.Read(src[:100])
	rand.Read(src[2*rawBlock:])
	disk := bytes.Repeat([]byte{0xAA}, 8*rawBlock) // old content
	f := &fakeRaw{b: disk}
	n, err := copyRaw(f, bytes.NewReader(src), int64(len(src)), int64(len(disk)), func(int64) {})
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(f.b[:len(src)], src) {
		t.Fatal("Inhalt weicht ab")
	}
	if n != 2*rawBlock+512 {
		t.Errorf("%d Bytes mit Daten, erwartet %d", n, 2*rawBlock+512)
	}
	// block 1 is zero; behind the copy one MiB, and the last MiB of the disk
	want := [][2]int64{{rawBlock, rawBlock}, {int64(len(src)), rawBlock}, {7 * rawBlock, rawBlock}}
	if len(f.zeros) != len(want) {
		t.Fatalf("Verworfen: %v, erwartet %v", f.zeros, want)
	}
	for i := range want {
		if f.zeros[i] != want[i] {
			t.Errorf("Verworfen: %v, erwartet %v", f.zeros, want)
		}
	}
	if !bytes.Equal(f.b[8*rawBlock-16:], make([]byte, 16)) {
		t.Error("Ende der Platte nicht gelöscht")
	}

	// a backup shorter than its disk size is an error
	if _, err := copyRaw(&fakeRaw{b: make([]byte, 4*rawBlock)}, bytes.NewReader(src[:rawBlock]), int64(len(src)), 4*rawBlock, func(int64) {}); err == nil || !strings.Contains(err.Error(), "endet") {
		t.Errorf("zu kurzes Backup: %v", err)
	}
}

func TestFirmwareWarning(t *testing.T) {
	if firmwareWarning(2, "uefi") != "" || firmwareWarning(1, "bios") != "" {
		t.Error("Warnung trotz passender Firmware")
	}
	if !strings.Contains(firmwareWarning(2, "bios"), "UEFI") || !strings.Contains(firmwareWarning(1, "uefi"), "BIOS") {
		t.Error("Warnung fehlt")
	}
}
