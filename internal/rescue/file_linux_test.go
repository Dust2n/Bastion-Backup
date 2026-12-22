package rescue

import (
	"slices"
	"testing"
)

// lsblk lists partitions beside their disk, not below it. The disk of the
// export file must be found all the same, or it is offered as a target.
func TestParseDisks(t *testing.T) {
	for out, want := range map[string][]string{
		"/dev/sdb1 part\n/dev/sdb disk\n": {"/dev/sdb"},
		"/dev/mapper/vg-lv lvm\n/dev/sda3 part\n/dev/sda disk\n/dev/sdb1 part\n/dev/sdb disk\n": {"/dev/sda", "/dev/sdb"},
	} {
		if got := parseDisks(out); !slices.Equal(got, want) {
			t.Errorf("%q: %v", out, got)
		}
	}
}
