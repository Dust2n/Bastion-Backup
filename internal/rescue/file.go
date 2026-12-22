package rescue

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"sort"

	"bastion/internal/bundle"
	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/tui"
)

// A backup exported into a file is restored without a server: from a USB
// disk, a second internal disk or a DVD. Nothing here needs a network.

// bundleFile is an export file on a disk of this machine.
type bundleFile struct {
	path  string
	size  int64
	disks []string // the disks it is on, paths as in TargetDisk
}

// bundlesIn lists the export files in a folder and the folders directly in it.
func bundlesIn(root string) []bundleFile {
	var out []bundleFile
	for _, pat := range []string{"*" + bundle.Ext, filepath.Join("*", "*"+bundle.Ext)} {
		names, _ := filepath.Glob(filepath.Join(root, pat))
		for _, p := range names {
			f, err := os.Open(p)
			if err != nil {
				continue
			}
			st, err := f.Stat()
			if err == nil && st.Mode().IsRegular() && bundle.Is(f) {
				out = append(out, bundleFile{path: p, size: st.Size()})
			}
			f.Close()
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].path < out[j].path })
	return out
}

// disks returns the disks a restore may write to: never the one the backup
// is read from.
func (s *session) disks() ([]TargetDisk, error) {
	all, err := listDisks()
	if err != nil || !s.fromFile {
		return all, err
	}
	var out []TargetDisk
	for _, d := range all {
		if !slices.Contains(s.fileDisks, d.Path) {
			out = append(out, d)
		}
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("die Exportdatei liegt auf dem einzigen Datenträger dieses Rechners. Bitte auf einen anderen kopieren")
	}
	return out, nil
}

// chooseFile lets the user pick an export file and asks for its password.
func (s *session) chooseFile(files []bundleFile) (*proto.RestoreTicket, error) {
	if len(files) == 0 {
		return nil, fmt.Errorf("keine Exportdatei (*%s) gefunden. Datenträger anschließen und die Datei ins Hauptverzeichnis oder in einen Ordner darin legen", bundle.Ext)
	}
	n := 0
	rows := make([][]string, len(files))
	for i, f := range files {
		rows[i] = []string{filepath.Base(f.path), layout.Human(f.size), filepath.Dir(f.path)}
	}
	if n = s.ui.selectRow("Exportdatei wählen", nil, []string{"Datei", "Größe", "Ordner"}, rows, []int{44, 11, 18}); n < 0 {
		return nil, nil
	}
	pass, ok := s.ui.password("Exportdatei", "Passwort der Datei:")
	if !ok {
		return nil, nil
	}
	r, err := bundle.Open(files[n].path, pass)
	if err != nil {
		return nil, err
	}
	fail := func(err error) (*proto.RestoreTicket, error) {
		r.Close()
		return nil, err
	}
	snap := r.Snapshot
	volume := r.Info.Volume
	switch snap.Kind {
	case "image":
		if snap.OS != runtime.GOOS {
			return fail(fmt.Errorf("%s ist ein %s-System. Dafür das Rettungssystem für %[2]s starten", snap.Hostname, map[string]string{"windows": "Windows", "linux": "Linux"}[snap.OS]))
		}
	case "vm":
		if volume == "" {
			var vms [][]string
			for _, v := range snap.Volumes {
				vms = append(vms, []string{v.Key, layout.Human(v.Bytes)})
			}
			k := s.ui.selectRow("VM wählen", []string{"Ihre Platten werden auf die Datenträger dieses Rechners geschrieben."}, []string{"VM", "Größe"}, vms, []int{30, 12})
			if k < 0 {
				return fail(nil)
			}
			volume = snap.Volumes[k].Key
		}
	default:
		return fail(fmt.Errorf("die Datei enthält nur Dateien und Ordner, kein ganzes System. Bitte auf einem Bastion-Server importieren"))
	}
	if len(files[n].disks) == 0 {
		return fail(fmt.Errorf("es lässt sich nicht feststellen, auf welchem Datenträger die Datei liegt. Damit er nicht überschrieben wird, bitte eine USB-Platte verwenden"))
	}
	setZones(r.Info.Zones)
	s.fromFile, s.fileDisks = true, files[n].disks
	s.c = r.Client(volume)
	s.info = proto.RestoreInfo{Snapshot: snap, Volume: volume}
	return &proto.RestoreTicket{SnapshotID: snap.ID, DiskNumber: -1}, nil
}

func fileItem(files []bundleFile) tui.Item {
	desc := "Exportdatei von einer USB-Platte, ohne Server"
	if len(files) > 0 {
		desc = fmt.Sprintf("%d Exportdatei(en) gefunden, ohne Server", len(files))
	}
	return tui.Item{Label: "Von Datenträger wiederherstellen", Desc: desc}
}
