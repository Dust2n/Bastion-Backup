package platform

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"golang.org/x/sys/windows/registry"

	"bastion/internal/layout"
)

// attachScript mounts the images read-only and reports their disks like
// layoutScript, with temporary drive letters for the NTFS/ReFS data
// volumes (Windows gives a read-only disk none of its own on servers).
const attachScript = `
$files = @(%s)
$out = @()
foreach ($f in $files) {
  $img = Get-DiskImage -ImagePath $f
  if (-not $img.Attached) { $img = Mount-DiskImage -ImagePath $f -Access ReadOnly -PassThru }
  $d = $null
  for ($i = 0; $i -lt 50 -and -not $d; $i++) { $d = $img | Get-Disk -ErrorAction SilentlyContinue; if (-not $d) { Start-Sleep -Milliseconds 200 } }
  if (-not $d) { throw "${f}: Datenträger erscheint nicht" }
  if ($d.IsOffline) { Set-Disk -Number $d.Number -IsOffline $false; $d = Get-Disk -Number $d.Number }
  if ($d.IsOffline) { throw "${f}: Datenträger bleibt offline ($($d.OfflineReason))" }
  foreach ($p in @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue)) {
    $v = $null; try { $v = $p | Get-Volume -ErrorAction Stop } catch {}
    $data = ("$($p.GptType)" -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}') -or (@(6,7,11,12,14) -contains [int]$p.MbrType)
    if ($data -and $v -and @('NTFS','ReFS') -contains "$($v.FileSystem)" -and -not ("$($p.DriveLetter)".Trim([char]0).Trim())) {
      try { $p | Add-PartitionAccessPath -AssignDriveLetter -ErrorAction Stop } catch {}
    }
  }
  $out += [pscustomobject]@{
    Number = $d.Number; Size = $d.Size; Style = "$($d.PartitionStyle)"; Model = [IO.Path]::GetFileName($f);
    Serial = ""; System = $false; Signature = [uint32]$d.Signature;
    Partitions = @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue | ForEach-Object {
      $v = $null; try { $v = $_ | Get-Volume -ErrorAction Stop } catch {}
      [pscustomobject]@{
        Number = $_.PartitionNumber; Offset = $_.Offset; Size = $_.Size; GptType = "$($_.GptType)";
        MbrType = [int]$_.MbrType; Active = [bool]$_.IsActive; Letter = "$($_.DriveLetter)".Trim([char]0).Trim();
        Guid = "$($_.Guid)"; FS = "$($v.FileSystem)"; Label = "$($v.FileSystemLabel)"; Free = [int64]$v.SizeRemaining; VSize = [int64]$v.Size
      }
    })
  }
}
ConvertTo-Json -InputObject @($out) -Depth 6 -Compress`

func psList(files []string) string {
	q := make([]string, len(files))
	for i, f := range files {
		q[i] = "'" + strings.ReplaceAll(f, "'", "''") + "'"
	}
	return strings.Join(q, ",")
}

// AttachImages attaches VHD(X) files read-only and works out the layout and
// drive letters of the machine they came from. Detach removes them again.
func AttachImages(files []string) (*Imported, error) {
	if len(files) == 0 {
		return nil, fmt.Errorf("keine Image-Datei angegeben")
	}
	for _, f := range files {
		ext := strings.ToLower(filepath.Ext(f))
		if ext != ".vhdx" && ext != ".vhd" {
			return nil, fmt.Errorf("%s: nur VHDX- oder VHD-Dateien können importiert werden", f)
		}
		if _, err := os.Stat(f); err != nil {
			return nil, fmt.Errorf("%s: %w", f, err)
		}
	}
	im := &Imported{detach: func() {
		PowerShell(fmt.Sprintf(`foreach ($f in @(%s)) { Dismount-DiskImage -ImagePath $f -ErrorAction SilentlyContinue | Out-Null }`, psList(files)))
	}}
	out, err := PowerShell(fmt.Sprintf(attachScript, psList(files)))
	if err != nil {
		im.Detach()
		return nil, fmt.Errorf("Image einbinden: %w", err)
	}
	var disks []psDisk
	if err := json.Unmarshal([]byte(out), &disks); err != nil {
		im.Detach()
		return nil, fmt.Errorf("Image einbinden: %w", err)
	}

	// the Windows volume is the one with a system registry
	sysTemp := ""
	for _, d := range disks {
		for _, p := range d.Partitions {
			if p.Letter != "" && sysTemp == "" {
				if _, err := os.Stat(p.Letter + `:\Windows\System32\config\SYSTEM`); err == nil {
					sysTemp = p.Letter
				}
			}
		}
	}
	devices := map[string][]byte{}
	if sysTemp != "" {
		if err := im.readRegistry(sysTemp+`:\Windows\System32\config`, devices); err != nil {
			im.Warnings = append(im.Warnings, "Registry im Image nicht lesbar: "+err.Error())
		}
	} else {
		im.Warnings = append(im.Warnings, "kein Windows im Image gefunden: das Backup taugt nur zur Datei-Wiederherstellung")
	}
	orig, warns := originalLetters(disks, devices, sysTemp)
	im.Warnings = append(im.Warnings, warns...)

	// layout as on the original machine; read through the temporary letters
	source := map[string]string{}
	view := make([]psDisk, len(disks))
	for i, d := range disks {
		d.Number = i // order of the files: the first one is the first disk
		parts := make([]psPart, len(d.Partitions))
		for j, p := range d.Partitions {
			if o, ok := orig[p.Letter]; ok {
				source[o+":"] = p.Letter + `:\`
				if p.Letter == sysTemp {
					d.System = true
				}
				p.Letter = o
			} else {
				p.Letter = ""
			}
			parts[j] = p
		}
		d.Partitions = parts
		view[i] = d
	}
	windir := ""
	if sysTemp != "" {
		windir = orig[sysTemp] + ":"
	}
	m := buildLayout(view, windir)
	m.Firmware = "bios"
	for _, d := range m.Disks {
		for _, p := range d.Partitions {
			if p.Role == layout.RoleESP {
				m.Firmware = "uefi"
			}
		}
	}
	im.Layout = m
	for _, v := range ImageVolumes(m) {
		src, ok := source[v.Key]
		if !ok {
			continue
		}
		v.Source = src
		im.Volumes = append(im.Volumes, v)
	}
	if len(im.Volumes) == 0 {
		im.Detach()
		return nil, fmt.Errorf("im Image wurde kein lesbares NTFS- oder ReFS-Volume gefunden")
	}
	return im, nil
}

// readRegistry loads copies of the image's SYSTEM and SOFTWARE hives (the
// originals are on a read-only disk and may need their logs applied).
func (im *Imported) readRegistry(dir string, devices map[string][]byte) error {
	tmp, err := os.MkdirTemp("", "bastion-import-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(tmp)
	for _, hive := range []string{"SYSTEM", "SOFTWARE"} {
		for _, ext := range []string{"", ".LOG1", ".LOG2"} {
			b, err := os.ReadFile(filepath.Join(dir, hive+ext))
			if err != nil {
				if ext == "" {
					return err
				}
				continue
			}
			if err := os.WriteFile(filepath.Join(tmp, hive+ext), b, 0o600); err != nil {
				return err
			}
		}
	}
	load := func(name, file string) (func(), error) {
		key := `HKLM\BastionImport` + name
		if out, err := exec.Command("reg.exe", "load", key, file).CombinedOutput(); err != nil {
			return nil, fmt.Errorf("%s: %v %s", name, err, strings.TrimSpace(string(out)))
		}
		return func() { exec.Command("reg.exe", "unload", key).Run() }, nil
	}

	unload, err := load("System", filepath.Join(tmp, "SYSTEM"))
	if err != nil {
		return err
	}
	func() {
		defer unload()
		if k, err := registry.OpenKey(registry.LOCAL_MACHINE, `BastionImportSystem\MountedDevices`, registry.QUERY_VALUE); err == nil {
			names, _ := k.ReadValueNames(0)
			for _, n := range names {
				if l, ok := strings.CutPrefix(n, `\DosDevices\`); ok && len(l) == 2 && l[1] == ':' {
					if b, _, err := k.GetBinaryValue(n); err == nil {
						devices[strings.ToUpper(l[:1])] = b
					}
				}
			}
			k.Close()
		}
		cs := uint64(1)
		if k, err := registry.OpenKey(registry.LOCAL_MACHINE, `BastionImportSystem\Select`, registry.QUERY_VALUE); err == nil {
			if v, _, err := k.GetIntegerValue("Current"); err == nil && v > 0 {
				cs = v
			}
			k.Close()
		}
		if k, err := registry.OpenKey(registry.LOCAL_MACHINE, fmt.Sprintf(`BastionImportSystem\ControlSet%03d\Control\ComputerName\ComputerName`, cs), registry.QUERY_VALUE); err == nil {
			im.Hostname, _, _ = k.GetStringValue("ComputerName")
			k.Close()
		}
	}()

	unload, err = load("Software", filepath.Join(tmp, "SOFTWARE"))
	if err != nil {
		return err
	}
	defer unload()
	k, err := registry.OpenKey(registry.LOCAL_MACHINE, `BastionImportSoftware\Microsoft\Windows NT\CurrentVersion`, registry.QUERY_VALUE)
	if err != nil {
		return nil
	}
	defer k.Close()
	name, _, _ := k.GetStringValue("ProductName")
	disp, _, _ := k.GetStringValue("DisplayVersion")
	build, _, _ := k.GetStringValue("CurrentBuild")
	var n int
	fmt.Sscan(build, &n)
	if n >= 22000 {
		name = strings.Replace(name, "Windows 10", "Windows 11", 1)
	}
	im.OSVersion = strings.TrimSpace(fmt.Sprintf("%s %s (%s)", name, disp, build))
	return nil
}
