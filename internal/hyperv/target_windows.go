//go:build windows

package hyperv

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"golang.org/x/sys/windows"
)

// NewTarget returns the local Hyper-V host as restore target, or nil if
// Hyper-V is not installed.
func NewTarget() Target {
	if _, err := os.Stat(filepath.Join(os.Getenv("SystemRoot"), `System32\vmms.exe`)); err != nil {
		return nil
	}
	return winTarget{}
}

type winTarget struct{}

func (winTarget) Info(ctx context.Context) (TargetInfo, error) {
	var r TargetInfo
	if err := ps(ctx, inventoryScript, &r); err != nil {
		return TargetInfo{}, fmt.Errorf("Hyper-V-Host abfragen: %w", err)
	}
	r.BootTest = true
	r.ImageBootTest = r.ImageVM
	return r, nil
}

// validName rejects characters that Windows does not allow in folder names
// (the VM gets a folder of its name).
func validName(n string) error {
	if strings.TrimSpace(n) == "" {
		return fmt.Errorf("Name der VM fehlt")
	}
	if strings.ContainsFunc(n, func(r rune) bool { return !nameRune(r) }) || !filepath.IsLocal(n) || strings.TrimSpace(n) != n || strings.ContainsAny(n, `\/:*?"<>|`) || strings.HasSuffix(n, ".") || len(n) > 100 {
		return fmt.Errorf("Name %q ist als VM-Name nicht möglich", n)
	}
	return nil
}

func (winTarget) Create(ctx context.Context, vm VM, opt RestoreOptions, logf func(string, ...any)) (Build, error) {
	if err := validName(opt.Name); err != nil {
		return nil, err
	}
	if opt.Cluster != "" || opt.CSV != "" {
		path, err := clusterPath(ctx, vm, opt)
		if err != nil {
			return nil, err
		}
		opt.Path = path
	}
	var r struct {
		Exists bool   `json:"exists"`
		Path   string `json:"path"`
		Switch bool   `json:"switch"`
	}
	err := ps(ctx, fmt.Sprintf(`$name = %s; $path = %s; $sw = %s
if (-not $path) { $path = (Get-VMHost).VirtualMachinePath }
[pscustomobject]@{ exists = [bool](Get-VM -Name $name -ErrorAction SilentlyContinue); path = $path
  switch = (-not $sw) -or [bool](Get-VMSwitch -Name $sw -ErrorAction SilentlyContinue) } | ConvertTo-Json -Compress`,
		psq(opt.Name), psq(opt.Path), psq(opt.Network)), &r)
	if err != nil {
		return nil, err
	}
	if r.Exists {
		return nil, fmt.Errorf("Auf diesem Host gibt es schon eine VM namens %s", opt.Name)
	}
	if !r.Switch {
		return nil, fmt.Errorf("Virtueller Switch %s nicht gefunden", opt.Network)
	}
	if opt.TestOnly {
		// dynamic VHDX: only the data of an image takes space
		need := TestSpace(vm.Disks, true)
		if need <= 0 {
			return nil, fmt.Errorf("Plattengröße fehlt")
		}
		err := ps(ctx, fmt.Sprintf(`
 $disk=Get-Volume -FilePath %s
 if (!$disk -or $disk.SizeRemaining -lt %d) { throw 'Speicher für Testplatten einschließlich 1 GiB Reserve fehlt' }
 if (((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory * 1KB) -lt %d) { throw 'Arbeitsspeicher für Test-VM einschließlich 1 GiB Reserve fehlt' }
 `, psq(r.Path), need+(1<<30), vm.MemoryStartup+(1<<30)), nil)
		if err != nil {
			return nil, err
		}
	}
	dir := filepath.Join(r.Path, opt.Name)
	if err := os.MkdirAll(r.Path, 0755); err != nil {
		return nil, err
	}
	if err := os.Mkdir(dir, 0755); err != nil {
		return nil, fmt.Errorf("neuer VM-Ordner: %w", err)
	}
	if vm.TPM {
		logf("Die VM hatte ein vTPM. Sein Schlüssel ist nicht im Backup, die neue VM bekommt ein neues vTPM: BitLocker im Gast fragt dann nach dem Wiederherstellungsschlüssel.")
	}
	return &winBuild{vm: vm, opt: opt, base: r.Path, dir: dir, logf: logf, files: map[string]string{}}, nil
}

type winBuild struct {
	vm        VM
	opt       RestoreOptions
	base, dir string
	logf      func(string, ...any)
	files     map[string]string // original disk path -> new VHDX
	mounted   []string
	createdVM bool
	id        string
}

// vhdxName gives the new disk the file name of the original one.
func (b *winBuild) vhdxName(d Disk) string {
	base := DiskBaseName(d.Path)
	name := base + ".vhdx"
	for i := 2; ; i++ {
		used := false
		for _, f := range b.files {
			if strings.EqualFold(filepath.Base(f), name) {
				used = true
			}
		}
		if !used {
			return name
		}
		name = fmt.Sprintf("%s_%d.vhdx", base, i)
	}
}

// Disk creates a dynamic VHDX with 1 MiB blocks (with the default 32 MiB a
// sparsely used NTFS volume would need far more space than its data),
// attaches it through Hyper-V and takes the disk offline, so that Windows
// does not mount the partitions while they are written.
func (b *winBuild) Disk(ctx context.Context, d Disk, size int64) (DiskWriter, error) {
	path := filepath.Join(b.dir, "Virtual Hard Disks", b.vhdxName(d))
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return nil, err
	}
	b.files[d.Path] = path
	var r struct {
		Number int `json:"number"`
	}
	err := ps(ctx, fmt.Sprintf(`$p = %s
New-VHD -Path $p -SizeBytes %d -Dynamic -BlockSizeBytes 1MB | Out-Null
$disk = Mount-VHD -Path $p -NoDriveLetter -Passthru | Get-Disk
if (-not $disk.IsOffline) { Set-Disk -Number $disk.Number -IsOffline $true }
[pscustomobject]@{ number = $disk.Number } | ConvertTo-Json -Compress`, psq(path), size), &r)
	if err != nil {
		return nil, fmt.Errorf("Platte %s anlegen: %w", path, err)
	}
	b.mounted = append(b.mounted, path)
	phys := fmt.Sprintf(`\\.\PhysicalDrive%d`, r.Number)
	pp, _ := windows.UTF16PtrFromString(phys)
	var h windows.Handle
	for i := 0; ; i++ {
		h, err = windows.CreateFile(pp, windows.GENERIC_READ|windows.GENERIC_WRITE, windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE,
			nil, windows.OPEN_EXISTING, windows.FILE_FLAG_WRITE_THROUGH, 0)
		if err == nil {
			break
		}
		if i == 50 {
			b.dismount(ctx, path)
			return nil, fmt.Errorf("%s öffnen: %w", phys, err)
		}
		time.Sleep(100 * time.Millisecond)
	}
	b.logf("Platte %s angelegt (%d GiB)", path, size>>30)
	return &winDisk{b: b, path: path, f: os.NewFile(uintptr(h), phys)}, nil
}

func (b *winBuild) dismount(ctx context.Context, path string) error {
	err := ps(ctx, fmt.Sprintf(`Dismount-VHD -Path %s`, psq(path)), nil)
	if err == nil {
		for i, p := range b.mounted {
			if p == path {
				b.mounted = append(b.mounted[:i], b.mounted[i+1:]...)
				break
			}
		}
	}
	return err
}

type winDisk struct {
	b    *winBuild
	path string
	f    *os.File
}

func (d *winDisk) WriteAt(p []byte, off int64) (int, error) { return d.f.WriteAt(p, off) }
func (d *winDisk) ZeroFilled() bool                         { return true }
func (d *winDisk) Close() error {
	err := d.f.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
	defer cancel()
	if e := d.b.dismount(ctx, d.path); e != nil && err == nil {
		err = fmt.Errorf("Platte %s lösen: %w", d.path, e)
	}
	return err
}

// finishScript creates the VM from the settings in $spec (JSON).
const finishScript = `
$s = $spec | ConvertFrom-Json
$vm = New-VM -Name $s.name -Generation $s.generation -MemoryStartupBytes $s.memory -Path $s.base -NoVHD
Set-VM -VM $vm -ProcessorCount $s.cpus -AutomaticCheckpointsEnabled $false
if ($s.dynamic) { Set-VM -VM $vm -DynamicMemory -MemoryMinimumBytes $s.memory_min -MemoryMaximumBytes $s.memory_max }
Get-VMNetworkAdapter -VM $vm | Remove-VMNetworkAdapter
foreach ($d in @($s.disks)) {
  if ($d.controller -eq 'SCSI') {
    while (@(Get-VMScsiController -VM $vm).Count -le $d.number) { Add-VMScsiController -VM $vm }
  }
  Add-VMHardDiskDrive -VM $vm -ControllerType $d.controller -ControllerNumber $d.number -ControllerLocation $d.location -Path $d.path
}
foreach ($n in $s.nics) {
  $a = @{ VM = $vm; Name = $n.name; Passthru = $true }
  if ($s.switch) { $a.SwitchName = $s.switch }
  if ($n.mac) { $a.StaticMacAddress = $n.mac }
  $nic = Add-VMNetworkAdapter @a
  if ($n.vlan -gt 0) { Set-VMNetworkAdapterVlan -VMNetworkAdapter $nic -Access -VlanId $n.vlan }
}
if ($s.generation -eq 2) {
  $boot = Get-VMHardDiskDrive -VM $vm | Where-Object { $_.Path -eq $s.boot } | Select-Object -First 1
  if ($s.secure_boot) {
    $fa = @{ VM = $vm; EnableSecureBoot = 'On' }
    if ($s.template) { $fa.SecureBootTemplate = $s.template }
    Set-VMFirmware @fa
  } else { Set-VMFirmware -VM $vm -EnableSecureBoot Off }
  if ($boot) { Set-VMFirmware -VM $vm -FirstBootDevice $boot }
  if ($s.tpm) { Set-VMKeyProtector -VM $vm -NewLocalKeyProtector; Enable-VMTPM -VM $vm }
}
if ($s.start) { Start-VM -VM $vm }
[pscustomobject]@{ id = $vm.Id.Guid } | ConvertTo-Json -Compress
`

func (b *winBuild) createVM(ctx context.Context) error {
	type disk struct {
		Controller string `json:"controller"`
		Number     int    `json:"number"`
		Location   int    `json:"location"`
		Path       string `json:"path"`
	}
	type nic struct {
		Name string `json:"name"`
		MAC  string `json:"mac,omitempty"`
		VLAN int    `json:"vlan,omitempty"`
	}
	spec := struct {
		Name       string `json:"name"`
		Base       string `json:"base"`
		Generation int    `json:"generation"`
		CPUs       int    `json:"cpus"`
		Memory     int64  `json:"memory"`
		Dynamic    bool   `json:"dynamic"`
		MemMin     int64  `json:"memory_min"`
		MemMax     int64  `json:"memory_max"`
		SecureBoot bool   `json:"secure_boot"`
		Template   string `json:"template"`
		TPM        bool   `json:"tpm"`
		Switch     string `json:"switch"`
		Boot       string `json:"boot"`
		Start      bool   `json:"start"`
		Disks      []disk `json:"disks"`
		NICs       []nic  `json:"nics"`
	}{Name: b.opt.Name, Base: b.base, Generation: max(1, b.vm.Generation),
		CPUs: max(1, b.vm.CPUs), Memory: b.vm.MemoryStartup, Dynamic: b.vm.DynamicMemory, MemMin: b.vm.MemoryMinimum, MemMax: b.vm.MemoryMaximum,
		SecureBoot: b.vm.SecureBoot, Template: b.vm.SecureBootTemplate, TPM: b.vm.TPM && b.vm.Generation == 2,
		Switch: b.opt.Network, Start: b.opt.Start && b.opt.Cluster == "" && b.opt.RecoverySwitch == ""}
	if spec.Memory < 32<<20 {
		spec.Memory = 1 << 30
	}
	if spec.Dynamic && (spec.MemMin <= 0 || spec.MemMax < spec.Memory) {
		spec.Dynamic = false
	}
	for _, d := range BootDisksIDE(b.vm) {
		p, ok := b.files[d.Path]
		if !ok {
			continue // not in the backup (e.g. not part of the checkpoint)
		}
		ctrl := "SCSI"
		if strings.EqualFold(d.Controller, "IDE") {
			ctrl = "IDE"
		}
		spec.Disks = append(spec.Disks, disk{Controller: ctrl, Number: d.ControllerNumber, Location: d.Location, Path: p})
		if spec.Boot == "" {
			spec.Boot = p
		}
	}
	if len(spec.Disks) == 0 {
		return fmt.Errorf("keine Platte wiederhergestellt")
	}
	for _, n := range b.vm.NICs {
		x := nic{Name: n.Name, VLAN: n.VLAN}
		if b.opt.KeepMAC {
			x.MAC = n.MAC
		}
		spec.NICs = append(spec.NICs, x)
	}
	js, _ := json.Marshal(spec)
	var r struct {
		ID string `json:"id"`
	}
	b.createdVM = true // set before: New-VM may succeed and a later step fail
	if err := ps(ctx, "$spec = "+psq(string(js))+"\n"+finishScript, &r); err != nil {
		return fmt.Errorf("VM anlegen: %w", err)
	}
	b.id = r.ID
	if b.id == "" {
		return fmt.Errorf("VM-ID fehlt")
	}
	return nil
}

func (b *winBuild) Finish(ctx context.Context) (string, error) {
	if b.opt.RecoverySwitch != "" {
		if err := b.finishGuest(ctx); err != nil {
			return "", err
		}
		if b.opt.Start && b.opt.Cluster == "" {
			if err := ps(ctx, "Start-VM -VM (Get-VM -Id "+psq(b.id)+")", nil); err != nil {
				return "", fmt.Errorf("VM starten: %w", err)
			}
		}
	} else if err := b.createVM(ctx); err != nil {
		return "", err
	}
	if b.opt.Cluster != "" {
		if err := b.register(ctx); err != nil {
			return "", fmt.Errorf("Clusterrolle für %s: %w", b.opt.Name, err)
		}
		b.logf("Clusterrolle %s auf %s registriert", b.opt.Name, b.opt.Cluster)
	}
	desc := fmt.Sprintf("VM %s auf Hyper-V angelegt (%s)", b.opt.Name, b.dir)
	if b.opt.Start {
		desc += " und gestartet"
	}
	return desc, nil
}

// Abort removes the VM (if New-VM ran) and the folder with the new disks.
func (b *winBuild) Abort(ctx context.Context) {
	if err := b.remove(ctx); err != nil {
		b.logf("Automatische Bereinigung abgebrochen, %s prüfen: %v", b.dir, err)
	}
}

func (b *winBuild) RemoveTest(ctx context.Context) error {
	if !b.opt.TestOnly || !strings.HasPrefix(b.opt.Name, "btest-") {
		return fmt.Errorf("keine Test-VM")
	}
	return b.remove(ctx)
}

func (b *winBuild) CheckBoot(ctx context.Context) error {
	if !b.opt.TestOnly || b.id == "" {
		return fmt.Errorf("keine Test-VM")
	}
	b.logf("Prüfe Netzwerkisolation und Hyper-V-Heartbeat von %s", b.id)
	return ps(ctx, "$id = "+psq(b.id)+"\n$name = "+psq(b.opt.Name)+`
 $vm=Get-VM -Id $id
 if ($vm.Name -ne $name -or @(Get-VMNetworkAdapter -VM $vm).Count -ne 0) {throw 'Test-VM oder Netzwerkisolation nicht bestätigt'}
 Set-VM -VM $vm -AutomaticStartAction Nothing
 Start-VM -VM $vm
 while ($true) {
   Start-Sleep -Seconds 4
   $vm=Get-VM -Id $id
   if ($vm.State -eq 'Off') {throw 'Test-VM vor Heartbeat ausgeschaltet'}
   if ($vm.State -eq 'Running' -and [string]$vm.Heartbeat -in @('OkApplicationsHealthy','OkApplicationsUnknown')) {break}
 }
 `, nil)
}

func (b *winBuild) remove(ctx context.Context) error {
	for _, p := range append([]string(nil), b.mounted...) {
		b.dismount(ctx, p)
	}
	if b.createdVM {
		err := ps(ctx, "$id = "+psq(b.id)+"\n$dir = "+psq(b.dir)+"\n$cluster = "+psq(b.opt.Cluster)+`
$vm = Get-VM | Where-Object { $_.Path -and $_.Path.TrimEnd('\') -eq $dir -and (!$id -or $_.Id -eq $id) }
if (@($vm).Count -gt 1) { throw 'VM-Zuordnung nicht eindeutig' }
if ($vm) {
  if ($cluster) {
    Import-Module FailoverClusters
    if ((Get-Cluster).Name -ne $cluster) { throw 'Cluster nicht erreichbar' }
    $role = Get-ClusterGroup -VMId $vm.Id -ErrorAction SilentlyContinue
    if ($role) {
      Stop-ClusterGroup -InputObject $role -Wait 90 | Out-Null
      Remove-ClusterGroup -InputObject $role -RemoveResources -Force
    }
  }
  if ((Get-VM -Id $vm.Id).State -ne 'Off') { Stop-VM -VM $vm -TurnOff -Force }
  Remove-VM -VM $vm -Force
} elseif ($id) { throw 'VM wurde verschoben oder entfernt' }
$seed = Join-Path $dir 'BastionRescue\seed.vhdx'
if ((Test-Path -LiteralPath $seed) -and (Get-VHD -Path $seed).Attached) { Dismount-VHD -Path $seed }
`, nil)
		if err != nil {
			return err
		}
	}
	return os.RemoveAll(b.dir)
}
