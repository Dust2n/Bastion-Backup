package platform

import (
	"fmt"
	"regexp"
	"strconv"
	"strings"
	"time"
)

// AcronisArchive is an Acronis backup archive (.tibx, .tib) in a local or
// shared folder, read through the Acronis agent installed on the machine
// (acrocmd): the format is not documented.
type AcronisArchive struct {
	Path            string // \\server\share\folder\PC1.tibx
	User, Password  string // for the share ("" = the agent's own access)
	ArchivePassword string // for an encrypted archive
	BackupID        string // "" = the newest backup
}

// AcronisCatalog lists the archives found below an Acronis backup location.
type AcronisCatalog struct {
	Path     string               `json:"path"`
	Scanned  int64                `json:"scanned"`
	Folders  int                  `json:"folders"`
	Archives []AcronisArchiveInfo `json:"archives"`
	Errors   []string             `json:"errors,omitempty"` // folders that could not be read
}

type AcronisArchiveInfo struct {
	Path     string              `json:"path"`   // as acrocmd opens it: folder\name.tibx
	Folder   string              `json:"folder"` // relative to the location
	Name     string              `json:"name"`
	Size     int64               `json:"size"`
	Modified int64               `json:"modified"`
	Kind     string              `json:"kind,omitempty"` // disk, file, …
	Backups  []AcronisBackupInfo `json:"backups,omitempty"`
	Volumes  []AcronisVolumeInfo `json:"volumes,omitempty"` // of the newest backup
	Error    string              `json:"error,omitempty"`
}

type AcronisBackupInfo struct {
	ID   string `json:"id"`
	Type string `json:"type"` // full, incremental, differential
	Time int64  `json:"time"`
	Size int64  `json:"size"`
}

type AcronisVolumeInfo struct {
	Letter string `json:"letter,omitempty"`
	Label  string `json:"label,omitempty"`
	FS     string `json:"fs"`
	Size   int64  `json:"size"`
}

// acronisBackup is one backup (point in time) of an archive.
type acronisBackup struct {
	ID   string
	Type string
	Time time.Time
	Size int64
}

// acronisArchiveName is one line of `acrocmd list archives --output=raw`:
// "<name>\t<type>\t<last change>".
type acronisArchiveName struct{ Name, Kind string }

func parseAcronisArchives(out string) []acronisArchiveName {
	var list []acronisArchiveName
	for _, l := range strings.Split(strings.ReplaceAll(out, "\r", ""), "\n") {
		f := strings.Split(l, "\t")
		if len(f) < 2 || strings.TrimSpace(f[0]) == "" || strings.HasPrefix(l, " ") {
			continue
		}
		list = append(list, acronisArchiveName{Name: strings.TrimSpace(f[0]), Kind: strings.TrimSpace(f[1])})
	}
	return list
}

// info turns a parsed backup into its catalog form.
func (b acronisBackup) info() AcronisBackupInfo {
	i := AcronisBackupInfo{ID: b.ID, Type: b.Type, Size: b.Size}
	if !b.Time.IsZero() {
		i.Time = b.Time.Unix()
	}
	return i
}

func acronisVolumes(disks []acronisDisk) []AcronisVolumeInfo {
	var out []AcronisVolumeInfo
	for _, d := range disks {
		for _, p := range d.Parts {
			out = append(out, AcronisVolumeInfo{Letter: p.Letter, Label: p.Label, FS: p.FS, Size: p.Size})
		}
	}
	return out
}

// acronisPart is one volume in a backup, as `acrocmd list content` names it.
type acronisPart struct {
	Disk, Number int
	Label        string // without the drive letter
	Letter       string // original drive letter ("C"), "" for none
	Flags        string // e.g. "Pri,Sys"
	Size         int64  // rounded by acrocmd
	FS           string // ntfs, fat32, refs, …
	GUID         string
}

type acronisDisk struct {
	Number int
	Size   int64
	Style  string // GPT | MBR
	Parts  []acronisPart
}

var acronisTimeLayouts = []string{"02.01.2006 15:04:05", "1/2/2006 3:04:05 PM", "2006-01-02 15:04:05", "01/02/2006 15:04:05", "02/01/2006 15:04:05"}

// parseAcronisBackups reads `acrocmd list backups --output=raw`:
// "<GUID>\t<type>\t<flag>\t<time>\t<size>". The newest backup comes last
// if the time can not be read.
func parseAcronisBackups(out string) []acronisBackup {
	var list []acronisBackup
	for _, l := range strings.Split(strings.ReplaceAll(out, "\r", ""), "\n") {
		f := strings.Split(l, "\t")
		if len(f) < 4 || !guidRE.MatchString(strings.TrimSpace(f[0])) {
			continue
		}
		b := acronisBackup{ID: strings.TrimSpace(f[0]), Type: strings.TrimSpace(f[1])}
		if len(f) > 4 {
			b.Size = parseAcronisSize(strings.TrimSpace(f[4]))
		}
		for _, lay := range acronisTimeLayouts {
			if t, err := time.ParseInLocation(lay, strings.TrimSpace(f[3]), time.Local); err == nil {
				b.Time = t
				break
			}
		}
		list = append(list, b)
	}
	return list
}

// newestAcronisBackup picks the most recent backup of the archive.
func newestAcronisBackup(list []acronisBackup) (acronisBackup, error) {
	if len(list) == 0 {
		return acronisBackup{}, fmt.Errorf("das Archiv enthält kein Backup")
	}
	best := list[len(list)-1]
	for _, b := range list {
		if !b.Time.IsZero() && b.Time.After(best.Time) {
			best = b
		}
	}
	return best, nil
}

var (
	guidRE      = regexp.MustCompile(`^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$`)
	partNumRE   = regexp.MustCompile(`^(\d+)-(\d+)$`)
	diskNumRE   = regexp.MustCompile(`^\S+ (\d+)$`) // "Disk 1"
	labelLetter = regexp.MustCompile(`^(.*?)\s*\(([A-Za-z]):\)$`)
)

// parseAcronisContent reads `acrocmd list content --output=raw` of a disk
// backup:
//
//	Disk 1	\Device\00000024		80 GB	PS_GPT	<GUID>
//	1-3	Windows (C:)	Pri,Sys	78,85 GB	NTFS	<GUID>
func parseAcronisContent(out string) ([]acronisDisk, error) {
	var disks []acronisDisk
	for _, l := range strings.Split(strings.ReplaceAll(out, "\r", ""), "\n") {
		f := strings.Split(l, "\t")
		if len(f) < 5 {
			continue
		}
		for i := range f {
			f[i] = strings.TrimSpace(f[i])
		}
		if m := partNumRE.FindStringSubmatch(f[0]); m != nil {
			d, _ := strconv.Atoi(m[1])
			n, _ := strconv.Atoi(m[2])
			p := acronisPart{Disk: d, Number: n, Label: f[1], Flags: f[2], Size: parseAcronisSize(f[3]),
				FS: strings.ToLower(strings.ReplaceAll(f[4], " ", ""))}
			if len(f) > 5 {
				p.GUID = f[5]
			}
			if lm := labelLetter.FindStringSubmatch(p.Label); lm != nil {
				p.Label, p.Letter = lm[1], strings.ToUpper(lm[2])
			}
			if len(disks) == 0 || disks[len(disks)-1].Number != d {
				disks = append(disks, acronisDisk{Number: d})
			}
			disks[len(disks)-1].Parts = append(disks[len(disks)-1].Parts, p)
			continue
		}
		if m := diskNumRE.FindStringSubmatch(f[0]); m != nil {
			n, _ := strconv.Atoi(m[1])
			d := acronisDisk{Number: n, Size: parseAcronisSize(f[3]), Style: "MBR"}
			if strings.Contains(strings.ToUpper(f[4]), "GPT") {
				d.Style = "GPT"
			}
			disks = append(disks, d)
		}
	}
	if len(disks) == 0 {
		return nil, fmt.Errorf("das Backup enthält keine Datenträger (kein Laufwerks-Backup?)")
	}
	return disks, nil
}

// parseAcronisSize reads sizes like "80 GB", "78,85 GB", "260 MB",
// "1.024,5 MB" or "19.588.874.240 Bytes" (German or English separators).
func parseAcronisSize(s string) int64 {
	f := strings.Fields(s)
	if len(f) == 0 {
		return 0
	}
	num := f[0]
	unit := ""
	if len(f) > 1 {
		unit = strings.ToUpper(f[1])
	}
	switch {
	case strings.Contains(num, ",") && strings.Contains(num, "."):
		if strings.LastIndex(num, ",") > strings.LastIndex(num, ".") {
			num = strings.ReplaceAll(num, ".", "") // 1.024,5
			num = strings.ReplaceAll(num, ",", ".")
		} else {
			num = strings.ReplaceAll(num, ",", "") // 1,024.5
		}
	case strings.Contains(num, ","):
		num = strings.ReplaceAll(num, ",", ".")
	case strings.Count(num, ".") > 1:
		num = strings.ReplaceAll(num, ".", "") // 19.588.874.240
	}
	v, err := strconv.ParseFloat(num, 64)
	if err != nil {
		return 0
	}
	mult := map[string]float64{"KB": 1 << 10, "MB": 1 << 20, "GB": 1 << 30, "TB": 1 << 40}[unit]
	if mult == 0 {
		mult = 1
	}
	return int64(v * mult)
}

// acronisArgs builds the location part of an acrocmd call. Credentials
// directly follow the object they belong to.
func acronisArgs(a AcronisArchive) ([]string, error) {
	p := strings.TrimSpace(a.Path)
	i := strings.LastIndexAny(p, `\/`)
	if i <= 0 || i == len(p)-1 {
		return nil, fmt.Errorf("%s: vollständigen Pfad zur Archivdatei angeben (z. B. \\\\server\\freigabe\\PC1.tibx)", p)
	}
	for _, s := range []string{a.User, a.Password, a.ArchivePassword} {
		if strings.Contains(s, ",") {
			return nil, fmt.Errorf("Benutzername und Passwörter dürfen für acrocmd kein Komma enthalten")
		}
	}
	args := []string{"--loc=" + p[:i]}
	if a.User != "" {
		args = append(args, "--credentials="+a.User+","+a.Password)
	}
	args = append(args, "--arc="+p[i+1:])
	if a.ArchivePassword != "" {
		args = append(args, "--password="+a.ArchivePassword)
	}
	return args, nil
}

// acronisLayout lays the backed-up partitions out like on the original
// disk: sizes from acrocmd (or the mounted volume), offsets 1 MiB aligned
// in their order. GPT disks get the Windows type GUIDs by role.
func acronisLayout(disks []acronisDisk, exact map[string][2]int64) []psDisk {
	const mib = 1 << 20
	var out []psDisk
	for i, d := range disks {
		pd := psDisk{Number: i, Style: d.Style, Model: "Acronis-Archiv"}
		off := int64(mib)
		for _, p := range d.Parts {
			size := p.Size
			key := fmt.Sprintf("%d-%d", p.Disk, p.Number)
			var vsize, free int64
			if e, ok := exact[key]; ok {
				vsize, free = e[0], e[1]
				if vsize > size || size-vsize < 64*mib {
					size = vsize
				}
			}
			size = (size + mib - 1) / mib * mib
			pp := psPart{Number: p.Number, Offset: off, Size: size, Letter: p.Letter, FS: strings.ToUpper(p.FS),
				Label: p.Label, Guid: p.GUID, VSize: vsize, Free: free}
			esp := p.FS == "fat32" && (strings.Contains(p.Flags, "Boot") || strings.EqualFold(p.Label, "SYSTEM") || strings.Contains(strings.ToLower(p.Label), "efi")) && d.Style == "GPT"
			switch {
			case d.Style == "GPT" && esp:
				pp.GptType = "{" + gptESP + "}"
			case d.Style == "GPT":
				pp.GptType = "{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}"
			case p.FS == "ntfs" || p.FS == "refs":
				pp.MbrType = 7
				pp.Active = strings.Contains(p.Flags, "Act") || (p.Letter == "" && strings.Contains(p.Flags, "Boot"))
			case strings.HasPrefix(p.FS, "fat"):
				pp.MbrType = 0x0c
			}
			if d.Style == "GPT" && esp {
				off += size + 16*mib // the MSR (not in Acronis backups) follows the ESP
			} else {
				off += size
			}
			pd.Partitions = append(pd.Partitions, pp)
		}
		pd.Size = d.Size
		if pd.Size < off+mib {
			pd.Size = off + mib
		}
		out = append(out, pd)
	}
	return out
}
