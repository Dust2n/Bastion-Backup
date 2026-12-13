package rescue

import (
	"testing"

	"bastion/internal/layout"
)

func TestGuestDiskMapping(t *testing.T) {
	src := []layout.Disk{{Size: 10 << 30}, {Size: 20 << 30}}
	dst := []TargetDisk{{Number: 5, Size: 20 << 30}, {Number: 1, Size: 128 << 20}, {Number: 2, Size: 10 << 30}}
	got, err := matchGuestDisks(src, dst)
	if err != nil || got[0].Number != 2 || got[1].Number != 5 {
		t.Fatalf("falsche Zuordnung: %+v, %v", got, err)
	}
	for _, bad := range [][]TargetDisk{dst[:2], append(dst, dst[0])} {
		if _, err := matchGuestDisks(src, bad); err == nil {
			t.Fatal("fehlendes oder doppeltes Ziel nicht erkannt")
		}
	}
}
