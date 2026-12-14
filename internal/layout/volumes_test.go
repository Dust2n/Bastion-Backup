package layout

import (
	"reflect"
	"testing"
)

func winMachine() *Machine {
	return &Machine{OS: "windows", Firmware: "uefi", Disks: []Disk{
		{Number: 0, System: true, Partitions: []Partition{
			{Number: 1, Role: RoleESP, FS: "fat32"},
			{Number: 2, Role: RoleMSR},
			{Number: 3, Role: RoleSystem, FS: "ntfs", Mount: "C:", Volume: "C:"},
			{Number: 4, Role: RoleData, FS: "ntfs", Mount: "D:", Volume: "D:"},
		}},
		{Number: 1, Partitions: []Partition{{Number: 1, Role: RoleData, FS: "ntfs", Mount: "F:", Volume: "F:"}}},
	}}
}

func TestSkipVolumesWindows(t *testing.T) {
	m := winMachine()
	vols := m.Volumes()
	if len(vols) != 3 || !vols[0].Required || vols[1].Required || vols[2].Required || !vols[1].SystemDisk || vols[2].SystemDisk {
		t.Fatalf("volumes: %+v", vols)
	}
	skipped, kept := m.SkipVolumes([]string{"f:\\", "c:", "X:"})
	if !reflect.DeepEqual(skipped, []string{"F:"}) || !reflect.DeepEqual(kept, []string{"C:"}) {
		t.Fatalf("skipped=%v kept=%v", skipped, kept)
	}
	if m.Disks[1].Partitions[0].Volume != "" || m.Disks[0].Partitions[2].Volume != "C:" {
		t.Fatal("layout not updated")
	}
	// the restore still finds the system disk and leaves the data disk out
	if v := m.Volumes(); len(v) != 2 {
		t.Fatalf("after skip: %+v", v)
	}
}

func TestSkipVolumesLinux(t *testing.T) {
	m := &Machine{OS: "linux", Disks: []Disk{{Number: 0, System: true, Partitions: []Partition{
		{Number: 1, Role: RoleESP, FS: "vfat", Mount: "/boot/efi", Volume: "/boot/efi"},
		{Number: 2, Role: RoleLVM, Children: []Partition{
			{Role: RoleSystem, FS: "ext4", Mount: "/", Volume: "/"},
			{Role: RoleData, FS: "ext4", Mount: "/var", Volume: "/var"},
			{Role: RoleData, FS: "xfs", Mount: "/srv/data", Volume: "/srv/data"},
		}},
	}}}}
	skipped, kept := m.SkipVolumes([]string{"/", "/var/", "/srv/data/", "/boot/efi"})
	if !reflect.DeepEqual(skipped, []string{"/srv/data"}) || len(kept) != 3 {
		t.Fatalf("skipped=%v kept=%v", skipped, kept)
	}
}

func TestDriveExclude(t *testing.T) {
	for in, want := range map[string]string{"F:": "F:", "f:\\": "F:", "F:/*": "F:", " F:\\* ": "F:", "F:\\Daten": "", "*.tmp": "", "/data": ""} {
		got, ok := DriveExclude(in)
		if got != want || ok != (want != "") {
			t.Errorf("%q: %q %v", in, got, ok)
		}
	}
}
