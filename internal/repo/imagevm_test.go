package repo

import (
	"testing"

	"bastion/internal/layout"
)

func TestImageDisks(t *testing.T) {
	s := Snapshot{Kind: "image", OS: "windows", Hostname: "bastion-w01",
		Volumes: []Volume{{Key: "C:"}, {Key: "D:"}},
		Layout: &layout.Machine{Firmware: "uefi", Disks: []layout.Disk{
			{Number: 1, Style: "gpt", Size: 80 * layout.GiB, Partitions: []layout.Partition{
				{Role: layout.RoleData, Volume: "D:", Size: 79 * layout.GiB}}},
			{Number: 0, Style: "gpt", Size: 80 * layout.GiB, Partitions: []layout.Partition{
				{Role: layout.RoleESP, Size: 260 * layout.MiB},
				{Role: layout.RoleSystem, Volume: "C:", Size: 79 * layout.GiB}}},
		}}}
	d, err := s.ImageDisks()
	if err != nil || len(d) != 2 || !d[0].System || d[0].Number != 0 || d[0].Size == d[1].Size {
		t.Fatalf("Platten: %+v, %v", d, err)
	}
	s.Volumes = append(s.Volumes, Volume{Key: "E:"})
	if _, err := s.ImageDisks(); err == nil {
		t.Fatal("nicht zugeordnetes Volume akzeptiert")
	}
	s.Volumes = s.Volumes[:2]
	s.Kind = "files"
	if _, err := s.ImageDisks(); err == nil {
		t.Fatal("Datei-Backup akzeptiert")
	}
}

func TestImageDisksLinuxLVM(t *testing.T) {
	s := Snapshot{Kind: "image", OS: "linux", Volumes: []Volume{{Key: "/"}},
		Layout: &layout.Machine{Firmware: "bios", Disks: []layout.Disk{
			{Style: "mbr", Size: 32 * layout.GiB, Partitions: []layout.Partition{
				{Role: layout.RoleLVM, VG: "vg", Size: 31 * layout.GiB, Children: []layout.Partition{
					{Role: layout.RoleSystem, Volume: "/", Size: 30 * layout.GiB}}}}}}}}
	if d, err := s.ImageDisks(); err != nil || len(d) != 1 || !d[0].System {
		t.Fatalf("Linux: %+v, %v", d, err)
	}
}
