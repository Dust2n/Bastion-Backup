package platform

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"syscall"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// acrocmdPath finds the command line tool of the Acronis agent.
func acrocmdPath() (string, error) {
	for _, base := range []string{os.Getenv("ProgramFiles"), `C:\Program Files`} {
		p := filepath.Join(base, "Acronis", "CommandLineTool", "acrocmd.exe")
		if _, err := os.Stat(p); err == nil {
			return p, nil
		}
	}
	return "", fmt.Errorf("auf diesem Rechner ist kein Acronis-Agent mit Kommandozeilenwerkzeug (acrocmd.exe) installiert: " +
		"für den Import von .tibx-Archiven einen Rechner mit Acronis Cyber Protect und Bastion-Agent wählen")
}

var acrocmdNoise = regexp.MustCompile(`^\s*(\$module|CommandID|Tol::|Fehler:|Error:|code =|FailCount|` + "`" + `anonymous|.*\.cpp\(\d+\)|.*: c:\\b\\)`)

// acrocmd runs the tool and returns its output; a failure carries the
// readable lines of its message. Mounting and listing a large archive on a
// slow share take a while, but never this long.
func acrocmd(exe string, args ...string) (string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Minute)
	defer cancel()
	cmd := exec.CommandContext(ctx, exe, args...)
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true}
	out, err := cmd.CombinedOutput()
	text := strings.ReplaceAll(string(out), "\r", "")
	if err == nil {
		return text, nil
	}
	var msg []string
	for _, l := range strings.Split(text, "\n") {
		l = strings.TrimSpace(l)
		if l == "" || acrocmdNoise.MatchString(l) || strings.HasPrefix(l, "Total time") || strings.Contains(l, "error occurred while executing") {
			continue
		}
		msg = append(msg, l)
		if len(msg) == 4 {
			break
		}
	}
	if len(msg) == 0 {
		return text, fmt.Errorf("acrocmd %s: %v", args[0], err)
	}
	return text, fmt.Errorf("acrocmd %s: %s", args[0], strings.Join(msg, " · "))
}

// freeLetters returns n unused drive letters, from Z downwards.
func freeLetters(n int) ([]string, error) {
	mask, err := windows.GetLogicalDrives()
	if err != nil {
		return nil, err
	}
	var out []string
	for c := 'Z'; c >= 'D' && len(out) < n; c-- {
		if mask&(1<<uint(c-'A')) == 0 {
			out = append(out, string(c))
		}
	}
	if len(out) < n {
		return nil, fmt.Errorf("nicht genug freie Laufwerksbuchstaben zum Einbinden (%d gebraucht)", n)
	}
	return out, nil
}

// MountAcronis mounts the newest backup of an Acronis disk archive
// read-only through the Acronis agent and works out the layout of the
// machine it came from. Detach unmounts it again.
func MountAcronis(a AcronisArchive) (*Imported, error) {
	exe, err := acrocmdPath()
	if err != nil {
		return nil, err
	}
	loc, err := acronisArgs(a)
	if err != nil {
		return nil, err
	}
	out, err := acrocmd(exe, append(append([]string{"list", "backups"}, loc...), "--output=raw")...)
	if err != nil {
		return nil, err
	}
	list := parseAcronisBackups(out)
	b, err := newestAcronisBackup(list)
	if err != nil {
		return nil, err
	}
	if a.BackupID != "" {
		found := false
		for _, x := range list {
			if strings.EqualFold(x.ID, a.BackupID) {
				b, found = x, true
			}
		}
		if !found {
			return nil, fmt.Errorf("Backup %s ist nicht (mehr) im Archiv", a.BackupID)
		}
	}
	sel := append(append([]string{}, loc...), "--backup="+b.ID)
	out, err = acrocmd(exe, append(append([]string{"list", "content"}, sel...), "--output=raw")...)
	if err != nil {
		return nil, err
	}
	disks, err := parseAcronisContent(out)
	if err != nil {
		return nil, err
	}

	// mount the volumes Bastion reads (NTFS, ReFS)
	var vols []string
	for _, d := range disks {
		for _, p := range d.Parts {
			if p.FS == "ntfs" || p.FS == "refs" {
				vols = append(vols, fmt.Sprintf("%d-%d", p.Disk, p.Number))
			}
		}
	}
	if len(vols) == 0 {
		return nil, fmt.Errorf("das Backup enthält kein NTFS- oder ReFS-Volume")
	}
	letters, err := freeLetters(len(vols))
	if err != nil {
		return nil, err
	}
	im := &Imported{Time: b.Time}
	mounted := []string{}
	defined := map[string]string{} // letter -> device we linked it to
	im.detach = func() {
		for l, dev := range defined {
			removeLetter(l, dev)
		}
		for _, l := range mounted {
			acrocmd(exe, "umount", "--letter="+l)
		}
	}
	// one volume at a time: with credentials for a share, Acronis puts the
	// drive letter into the logon session of that account, where this
	// service does not see it. The volume device itself is global; the new
	// one gets a letter here.
	for i, v := range vols {
		before := acronisDevices()
		if _, err := acrocmd(exe, append(append([]string{"mount"}, sel...), "--volume="+v, "--letter="+letters[i])...); err != nil {
			im.Detach()
			return nil, err
		}
		mounted = append(mounted, letters[i])
		dev, err := visibleLetter(letters[i], before)
		if err != nil {
			im.Detach()
			return nil, fmt.Errorf("Volume %s: %v", v, err)
		}
		if dev != "" {
			defined[letters[i]] = dev
		}
	}
	temp := map[string]string{} // "1-3" -> "Z"
	exact := map[string][2]int64{}
	for i, v := range vols {
		l := letters[i]
		temp[v] = l
		root := l + `:\`
		for j := 0; j < 50; j++ {
			if _, err := os.Stat(root); err == nil {
				break
			}
			time.Sleep(200 * time.Millisecond)
		}
		var free, total, totalFree uint64
		p, _ := windows.UTF16PtrFromString(root)
		if windows.GetDiskFreeSpaceEx(p, &free, &total, &totalFree) == nil {
			exact[v] = [2]int64{int64(total), int64(totalFree)}
		}
	}

	// the original drive letters come from Acronis; the system registry
	// names the machine
	sysTemp, sysKey := "", ""
	for _, v := range vols {
		if _, err := os.Stat(temp[v] + `:\Windows\System32\config\SYSTEM`); err == nil {
			sysTemp, sysKey = temp[v], v
			break
		}
	}
	if sysTemp != "" {
		if err := im.readRegistry(sysTemp+`:\Windows\System32\config`, map[string][]byte{}); err != nil {
			im.Warnings = append(im.Warnings, "Registry im Backup nicht lesbar: "+err.Error())
		}
	} else {
		im.Warnings = append(im.Warnings, "kein Windows im Backup gefunden: es taugt nur zur Datei-Wiederherstellung")
	}
	used := map[string]bool{}
	for di := range disks {
		for pi := range disks[di].Parts {
			if l := disks[di].Parts[pi].Letter; l != "" {
				used[l] = true
			}
		}
	}
	windir := ""
	next := 'D'
	for di := range disks {
		for pi := range disks[di].Parts {
			p := &disks[di].Parts[pi]
			key := fmt.Sprintf("%d-%d", p.Disk, p.Number)
			if _, ok := temp[key]; !ok {
				continue
			}
			if p.Letter == "" && key == sysKey {
				p.Letter = "C"
			}
			for p.Letter == "" && next <= 'Z' {
				if !used[string(next)] {
					p.Letter = string(next)
					used[p.Letter] = true
					im.Warnings = append(im.Warnings, fmt.Sprintf("Volume %q hatte keinen Laufwerksbuchstaben, gesichert als %s:", p.Label, p.Letter))
				}
				next++
			}
			if key == sysKey {
				windir = p.Letter + ":"
			}
		}
	}
	view := acronisLayout(disks, exact)
	m := buildLayout(view, windir)
	m.Firmware = "bios"
	for di, d := range m.Disks {
		if d.Style == "gpt" {
			m.Firmware = "uefi"
		}
		for _, p := range d.Partitions {
			if p.Volume == windir {
				m.Disks[di].System = true
			}
		}
	}
	im.Layout = m
	source := map[string]string{}
	for _, d := range disks {
		for _, p := range d.Parts {
			if l, ok := temp[fmt.Sprintf("%d-%d", p.Disk, p.Number)]; ok && p.Letter != "" {
				source[p.Letter+":"] = l + `:\`
			}
		}
	}
	for _, v := range ImageVolumes(m) {
		if src, ok := source[v.Key]; ok {
			v.Source = src
			im.Volumes = append(im.Volumes, v)
		}
	}
	if len(im.Volumes) == 0 {
		im.Detach()
		return nil, fmt.Errorf("im Backup wurde kein lesbares Volume gefunden")
	}
	return im, nil
}

var (
	modmpr                    = windows.NewLazySystemDLL("mpr.dll")
	procWNetAddConnection2W   = modmpr.NewProc("WNetAddConnection2W")
	procWNetCancelConnection2 = modmpr.NewProc("WNetCancelConnection2W")
)

type netResource struct {
	Scope, Type, DisplayType, Usage uint32
	LocalName, RemoteName           *uint16
	Comment, Provider               *uint16
}

// connectShare logs the agent on to the share of a UNC path with the given
// account, so that it can search the folders. The returned func logs off.
func connectShare(path, user, pass string) (func(), error) {
	parts := strings.Split(strings.TrimPrefix(path, `\\`), `\`)
	if !strings.HasPrefix(path, `\\`) || len(parts) < 2 || user == "" {
		return func() {}, nil
	}
	remote := `\\` + parts[0] + `\` + parts[1]
	nr := netResource{Type: 1 /* RESOURCETYPE_DISK */, RemoteName: windows.StringToUTF16Ptr(remote)}
	u := uintptr(unsafe.Pointer(windows.StringToUTF16Ptr(user)))
	p := uintptr(unsafe.Pointer(windows.StringToUTF16Ptr(pass)))
	r, _, _ := procWNetAddConnection2W.Call(uintptr(unsafe.Pointer(&nr)), p, u, 0)
	if r == 1219 { // ERROR_SESSION_CREDENTIAL_CONFLICT: drop the old connection and retry
		procWNetCancelConnection2.Call(uintptr(unsafe.Pointer(windows.StringToUTF16Ptr(remote))), 0, 1)
		r, _, _ = procWNetAddConnection2W.Call(uintptr(unsafe.Pointer(&nr)), p, u, 0)
	}
	if r != 0 {
		return func() {}, fmt.Errorf("Anmeldung an %s: %v", remote, windows.Errno(r))
	}
	return func() {
		procWNetCancelConnection2.Call(uintptr(unsafe.Pointer(windows.StringToUTF16Ptr(remote))), 0, 1)
	}, nil
}

// skipDirs are never searched for archives.
var skipDirs = map[string]bool{"$recycle.bin": true, "system volume information": true, "#recycle": true, "@recycle": true, ".snapshot": true, "#snapshot": true}

// ScanAcronis searches an Acronis backup location and all its subfolders
// for archives and lists their backups. Acronis names the folders after
// machines and plans, so they are searched however deep they lie.
func ScanAcronis(ctx context.Context, root AcronisArchive, logf func(string, ...any)) (*AcronisCatalog, error) {
	exe, err := acrocmdPath()
	if err != nil {
		return nil, err
	}
	base := strings.TrimRight(strings.TrimSpace(root.Path), `\/`)
	if base == "" {
		return nil, fmt.Errorf("kein Ordner angegeben")
	}
	logoff, err := connectShare(base, root.User, root.Password)
	if err != nil {
		return nil, err
	}
	defer logoff()
	if _, err := os.Stat(base); err != nil {
		return nil, fmt.Errorf("%s nicht erreichbar: %v", base, err)
	}
	cat := &AcronisCatalog{Path: base, Scanned: time.Now().Unix()}
	files := map[string][]os.DirEntry{} // folder -> archive files
	baseDepth := strings.Count(base, `\`)
	filepath.WalkDir(base, func(p string, d os.DirEntry, err error) error {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		if err != nil {
			cat.Errors = append(cat.Errors, err.Error())
			if d != nil && d.IsDir() {
				return filepath.SkipDir
			}
			return nil
		}
		if d.IsDir() {
			if p != base && (skipDirs[strings.ToLower(d.Name())] || strings.Count(p, `\`)-baseDepth > 12) {
				return filepath.SkipDir
			}
			cat.Folders++
			return nil
		}
		if ext := strings.ToLower(filepath.Ext(d.Name())); ext == ".tibx" || ext == ".tib" {
			files[filepath.Dir(p)] = append(files[filepath.Dir(p)], d)
		}
		return nil
	})
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	folders := make([]string, 0, len(files))
	for f := range files {
		folders = append(folders, f)
	}
	sort.Strings(folders)
	logf("%d Ordner durchsucht, Archivdateien in %d Ordnern", cat.Folders, len(folders))
	for _, folder := range folders {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		rel := strings.TrimPrefix(strings.TrimPrefix(folder, base), `\`)
		loc := func(name string) []string {
			args, _ := acronisArgs(AcronisArchive{Path: folder + `\` + name, User: root.User, Password: root.Password, ArchivePassword: root.ArchivePassword})
			return args
		}
		out, err := acrocmd(exe, append([]string{"list", "archives", "--loc=" + folder}, append(credArgs(root), "--output=raw")...)...)
		names := parseAcronisArchives(out)
		if err != nil || len(names) == 0 {
			// list the files themselves, so the folder shows up with its error
			msg := "Acronis erkennt hier kein Archiv"
			if err != nil {
				msg = err.Error()
			}
			for _, f := range files[folder] {
				ai := AcronisArchiveInfo{Path: folder + `\` + f.Name(), Folder: rel, Name: strings.TrimSuffix(f.Name(), filepath.Ext(f.Name())), Error: msg}
				if fi, err := f.Info(); err == nil {
					ai.Size, ai.Modified = fi.Size(), fi.ModTime().Unix()
				}
				cat.Archives = append(cat.Archives, ai)
			}
			continue
		}
		for _, n := range names {
			ai := AcronisArchiveInfo{Folder: rel, Name: n.Name, Kind: n.Kind, Path: folder + `\` + n.Name}
			// the archive's files: NAME.tibx, or NAME.tib and NAME_inc_….tib
			for _, f := range files[folder] {
				fn := f.Name()
				if strings.EqualFold(fn, n.Name+".tibx") {
					ai.Path = folder + `\` + fn
				}
				if strings.EqualFold(strings.TrimSuffix(fn, filepath.Ext(fn)), n.Name) || strings.HasPrefix(strings.ToLower(fn), strings.ToLower(n.Name)+"_") {
					if fi, err := f.Info(); err == nil {
						ai.Size += fi.Size()
						if m := fi.ModTime().Unix(); m > ai.Modified {
							ai.Modified = m
						}
					}
				}
			}
			out, err := acrocmd(exe, append(append([]string{"list", "backups"}, loc(n.Name)...), "--output=raw")...)
			if err != nil {
				ai.Error = err.Error()
				cat.Archives = append(cat.Archives, ai)
				continue
			}
			list := parseAcronisBackups(out)
			sort.SliceStable(list, func(i, j int) bool { return list[i].Time.Before(list[j].Time) })
			for _, b := range list {
				ai.Backups = append(ai.Backups, b.info())
			}
			if newest, err := newestAcronisBackup(list); err == nil {
				out, err := acrocmd(exe, append(append([]string{"list", "content"}, loc(n.Name)...), "--backup="+newest.ID, "--output=raw")...)
				if err == nil {
					if disks, err := parseAcronisContent(out); err == nil {
						ai.Volumes = acronisVolumes(disks)
					}
				} else {
					ai.Error = err.Error()
				}
			}
			cat.Archives = append(cat.Archives, ai)
		}
		logf("%s: %d Archive", orRoot(rel), len(names))
	}
	return cat, nil
}

func credArgs(a AcronisArchive) []string {
	if a.User == "" {
		return nil
	}
	return []string{"--credentials=" + a.User + "," + a.Password}
}

func orRoot(rel string) string {
	if rel == "" {
		return "(Hauptordner)"
	}
	return rel
}

var (
	modntdll                   = windows.NewLazySystemDLL("ntdll.dll")
	procNtOpenDirectoryObject  = modntdll.NewProc("NtOpenDirectoryObject")
	procNtQueryDirectoryObject = modntdll.NewProc("NtQueryDirectoryObject")
)

// acronisDevices lists the volumes the Acronis mounter created
// (\Device\AcronisVirtualVolumeN).
func acronisDevices() map[string]bool {
	out := map[string]bool{}
	name, err := windows.NewNTUnicodeString(`\Device`)
	if err != nil {
		return out
	}
	oa := windows.OBJECT_ATTRIBUTES{Length: uint32(unsafe.Sizeof(windows.OBJECT_ATTRIBUTES{})), ObjectName: name, Attributes: 0x40 /* OBJ_CASE_INSENSITIVE */}
	var h windows.Handle
	if r, _, _ := procNtOpenDirectoryObject.Call(uintptr(unsafe.Pointer(&h)), 1 /* DIRECTORY_QUERY */, uintptr(unsafe.Pointer(&oa))); r != 0 {
		return out
	}
	defer windows.CloseHandle(h)
	type dirInfo struct{ Name, Type windows.NTUnicodeString }
	buf := make([]byte, 4096)
	var ctx, n uint32
	for restart := uintptr(1); ; restart = 0 {
		r, _, _ := procNtQueryDirectoryObject.Call(uintptr(h), uintptr(unsafe.Pointer(&buf[0])), uintptr(len(buf)), 1, restart,
			uintptr(unsafe.Pointer(&ctx)), uintptr(unsafe.Pointer(&n)))
		if r != 0 {
			return out
		}
		d := (*dirInfo)(unsafe.Pointer(&buf[0]))
		if nm := d.Name.String(); strings.HasPrefix(strings.ToLower(nm), "acronisvirtualvolume") {
			out[nm] = true
		}
	}
}

// visibleLetter makes sure the letter Acronis mounted a volume on is seen
// by this service. Returns the device it linked the letter to, if it had
// to.
func visibleLetter(letter string, before map[string]bool) (string, error) {
	root := letter + `:\`
	for j := 0; j < 15; j++ {
		if _, err := os.Stat(root); err == nil {
			return "", nil
		}
		time.Sleep(200 * time.Millisecond)
	}
	var fresh []string
	for d := range acronisDevices() {
		if !before[d] {
			fresh = append(fresh, d)
		}
	}
	if len(fresh) != 1 {
		return "", fmt.Errorf("von Acronis eingehängtes Laufwerk %s: nicht sichtbar (%d neue Acronis-Volumes)", letter, len(fresh))
	}
	dev := `\Device\` + fresh[0]
	l, _ := windows.UTF16PtrFromString(letter + ":")
	t, _ := windows.UTF16PtrFromString(dev)
	if err := windows.DefineDosDevice(windows.DDD_RAW_TARGET_PATH, l, t); err != nil {
		return "", fmt.Errorf("Laufwerksbuchstabe %s: für %s: %v", letter, dev, err)
	}
	for j := 0; j < 25; j++ {
		if _, err := os.Stat(root); err == nil {
			return dev, nil
		}
		time.Sleep(200 * time.Millisecond)
	}
	removeLetter(letter, dev)
	return "", fmt.Errorf("%s (%s) nicht lesbar", root, dev)
}

func removeLetter(letter, dev string) {
	l, _ := windows.UTF16PtrFromString(letter + ":")
	t, _ := windows.UTF16PtrFromString(dev)
	windows.DefineDosDevice(windows.DDD_REMOVE_DEFINITION|windows.DDD_RAW_TARGET_PATH|windows.DDD_EXACT_MATCH_ON_REMOVE, l, t)
}
