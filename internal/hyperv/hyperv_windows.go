//go:build windows

package hyperv

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode/utf16"
	"unsafe"

	"golang.org/x/sys/windows"
)

// New returns the local Hyper-V host, or nil if Hyper-V is not installed.
// stateDir keeps the IDs of checkpoints that are in use, so that a
// checkpoint left behind by a crash is removed on the next run.
func New(stateDir string) Host {
	if _, err := os.Stat(filepath.Join(os.Getenv("SystemRoot"), `System32\vmms.exe`)); err != nil {
		return nil
	}
	return &winHost{state: filepath.Join(stateDir, "hyperv-checkpoints.json")}
}

type winHost struct {
	state string
	mu    sync.Mutex
}

// ---------- PowerShell ----------

func psq(s string) string { return "'" + strings.ReplaceAll(s, "'", "''") + "'" }

const psPrelude = `$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Import-Module Hyper-V
$ns = 'root\virtualization\v2'
function Wait-HvJob($r, $what) {
  if ($r.ReturnValue -eq 4096) {
    $job = [wmi]$r.Job
    while ($job.JobState -in 2,3,4) { Start-Sleep -Milliseconds 500; $job = [wmi]$r.Job }
    if ($job.JobState -ne 7) { throw "${what}: $($job.ErrorDescription) (Code $($job.ErrorCode))" }
  } elseif ($r.ReturnValue -ne 0) { throw "${what}: Hyper-V-Fehlercode $($r.ReturnValue)" }
}
`

// ps runs a script in Windows PowerShell (needed for the WMI cmdlets) and
// decodes the JSON it writes to out.
func ps(ctx context.Context, script string, out any) error {
	// errors go to stderr as plain text: without the catch, PowerShell
	// writes them as CLIXML when the output is redirected
	full := "try {\n" + psPrelude + script + "\n} catch {\n  [Console]::Error.WriteLine($_.Exception.Message)\n  exit 1\n}\n"
	u := utf16.Encode([]rune(full))
	b := make([]byte, len(u)*2)
	for i, c := range u {
		b[2*i], b[2*i+1] = byte(c), byte(c>>8)
	}
	cmd := exec.CommandContext(ctx, "powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
		"-InputFormat", "None", "-EncodedCommand", base64.StdEncoding.EncodeToString(b))
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true}
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		msg := strings.TrimSpace(stderr.String())
		if msg == "" {
			msg = err.Error()
		}
		return errors.New(msg)
	}
	if out == nil {
		return nil
	}
	if err := json.Unmarshal(bytes.TrimSpace(stdout.Bytes()), out); err != nil {
		return fmt.Errorf("Antwort von PowerShell nicht lesbar: %v: %.200s", err, stdout.String())
	}
	return nil
}

// ---------- VMs ----------

const listScript = `
$out = @(Get-VM | ForEach-Object {
  $vm = $_
  $fw = $null; $sec = $null
  if ($vm.Generation -eq 2) { $fw = Get-VMFirmware -VM $vm; $sec = Get-VMSecurity -VM $vm }
  [pscustomobject]@{
    id = $vm.Id.Guid; name = $vm.Name; state = "$($vm.State)"; generation = $vm.Generation
    version = "$($vm.Version)"; path = $vm.Path
    cpus = $vm.ProcessorCount; memory_startup = $vm.MemoryStartup; dynamic_memory = $vm.DynamicMemoryEnabled
    memory_minimum = $vm.MemoryMinimum; memory_maximum = $vm.MemoryMaximum
    secure_boot = ($fw -and "$($fw.SecureBoot)" -eq 'On'); secure_boot_template = "$($fw.SecureBootTemplate)"
    tpm = [bool]($sec -and $sec.TpmEnabled)
    nics = @($vm.NetworkAdapters | ForEach-Object {
      [pscustomobject]@{ name = $_.Name; switch = "$($_.SwitchName)"; mac = $_.MacAddress
        static_mac = -not $_.DynamicMacAddressEnabled; vlan = [int](Get-VMNetworkAdapterVlan -VMNetworkAdapter $_).AccessVlanId }
    })
    disks = @($vm.HardDrives | ForEach-Object {
      $size = 0
      if ($_.Path) { try { $size = (Get-VHD -Path $_.Path).Size } catch {} }
      [pscustomobject]@{ path = "$($_.Path)"; controller = "$($_.ControllerType)"
        controller_number = $_.ControllerNumber; location = $_.ControllerLocation; size = $size }
    })
  }
})
ConvertTo-Json -InputObject $out -Depth 5 -Compress
`

func (h *winHost) List(ctx context.Context) ([]VM, error) {
	var vms []VM
	if err := ps(ctx, listScript, &vms); err != nil {
		return nil, fmt.Errorf("VMs auflisten: %w", err)
	}
	return vms, nil
}

// ---------- checkpoints ----------

type cpRecord struct {
	VM   string `json:"vm"`
	ID   string `json:"id"`
	Name string `json:"name"`
}

func (h *winHost) records() []cpRecord {
	var r []cpRecord
	if b, err := os.ReadFile(h.state); err == nil {
		json.Unmarshal(b, &r)
	}
	return r
}

func (h *winHost) saveRecords(r []cpRecord) {
	b, _ := json.Marshal(r)
	tmp := h.state + ".tmp"
	if os.WriteFile(tmp, b, 0o600) == nil {
		os.Rename(tmp, h.state)
	}
}

func (h *winHost) remember(rec cpRecord) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.saveRecords(append(h.records(), rec))
}

func (h *winHost) forget(id string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	var keep []cpRecord
	for _, r := range h.records() {
		if !strings.EqualFold(r.ID, id) {
			keep = append(keep, r)
		}
	}
	h.saveRecords(keep)
}

// removeScriptBody removes the checkpoint whose ID is in $cpid. A
// checkpoint that is already gone counts as removed.
const removeScriptBody = `
function Remove-HvCheckpoint($cpid) {
  $s = Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSettingData -Filter "InstanceID='Microsoft:$cpid'"
  if ($s) {
    $svc = Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSnapshotService
    Wait-HvJob ($svc.DestroySnapshot($s)) 'Checkpoint entfernen'
  }
}
`

func removeScript(cpID string) string {
	return removeScriptBody + fmt.Sprintf("Remove-HvCheckpoint %s\n", psq(cpID))
}

// checkpointScript creates a recovery checkpoint. It is found through the
// WMI job (Get-VMSnapshot may not list it yet right afterwards); the
// frozen disks are the parents of the differencing disks the VM writes to
// from now on.
func checkpointScript(vmID string) string {
	return removeScriptBody + fmt.Sprintf(`
$id = %s
$vm = Get-WmiObject -Namespace $ns -Class Msvm_ComputerSystem -Filter "Name='$id'"
if (-not $vm) { throw 'VM nicht gefunden' }
$svc = Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSnapshotService
$running = $vm.EnabledState -eq 2
$consistency = if ($running) { 'crash' } else { 'offline' }
$levels = if ($running) { 1, 2 } else { 2 }
$snap = $null; $err = $null; $notes = @()
foreach ($lvl in $levels) {
  $set = ([wmiclass]"\\.\${ns}:Msvm_VirtualSystemSnapshotSettingData").CreateInstance()
  $set.ConsistencyLevel = $lvl            # 1 = application consistent, 2 = crash consistent
  $set.IgnoreNonSnapshottableDisks = $true
  $set.GuestBackupType = 2                # copy: application logs in the guest stay untouched
  try {
    $r = $svc.CreateSnapshot($vm, $set.GetText(2), 32768)
    Wait-HvJob $r 'Checkpoint'
    if ($r.ReturnValue -eq 4096) {
      $snap = ([wmi]$r.Job).GetRelated('Msvm_VirtualSystemSettingData') | Select-Object -First 1
    } else {
      $snap = [wmi]$r.ResultingSnapshot
    }
    if (-not $snap) { throw 'Der neue Checkpoint wurde nicht gefunden' }
    if ($lvl -eq 1) { $consistency = 'application' }
    $err = $null
    break
  } catch {
    $err = $_.Exception.Message
    if ($lvl -eq 1) { $notes += "Anwendungskonsistenter Checkpoint nicht möglich, sichere absturzkonsistent: $err" }
  }
}
if ($err) { throw $err }
$cpid = "$($snap.ConfigurationID)"
try {
  $disks = @(Get-VM -Id $id | Get-VMHardDiskDrive | Where-Object { $_.Path } | ForEach-Object {
    $frozen = (Get-VHD -Path $_.Path).ParentPath
    if (-not $frozen) {
      $notes += "$($_.Path) ist nicht Teil des Checkpoints und wird nicht gesichert"
    } else {
      [pscustomobject]@{ path = $frozen; controller = "$($_.ControllerType)"; controller_number = $_.ControllerNumber; location = $_.ControllerLocation }
    }
  })
} catch {
  $e = $_.Exception.Message
  try { Remove-HvCheckpoint $cpid } catch {}
  throw $e
}
[pscustomobject]@{ id = $cpid; name = $snap.ElementName; consistency = $consistency; notes = @($notes); disks = $disks } |
  ConvertTo-Json -Depth 4 -Compress
`, psq(vmID))
}

func (h *winHost) Checkpoint(ctx context.Context, vm VM, logf func(string, ...any)) (Checkpoint, error) {
	// a checkpoint left over from an interrupted backup would stay forever
	// and make the VM write into an ever longer chain of differencing disks
	for _, r := range h.records() {
		if strings.EqualFold(r.VM, vm.ID) {
			logf("VM %s: entferne übrig gebliebenen Checkpoint %s", vm.Name, r.Name)
			if err := ps(ctx, removeScript(r.ID), nil); err != nil {
				logf("VM %s: alter Checkpoint nicht entfernt: %v", vm.Name, err)
			} else {
				h.forget(r.ID)
			}
		}
	}

	var res struct {
		ID          string   `json:"id"`
		Name        string   `json:"name"`
		Consistency string   `json:"consistency"`
		Notes       []string `json:"notes"`
		Disks       []Disk   `json:"disks"`
	}
	if err := ps(ctx, checkpointScript(vm.ID), &res); err != nil {
		return nil, err
	}
	h.remember(cpRecord{VM: vm.ID, ID: res.ID, Name: res.Name})
	for _, n := range res.Notes {
		logf("VM %s: %s", vm.Name, n)
	}
	return &winCheckpoint{h: h, vm: vm.ID, id: res.ID, consistency: res.Consistency, disks: res.Disks}, nil
}

type winCheckpoint struct {
	h           *winHost
	vm, id      string
	consistency string
	disks       []Disk
	once        sync.Once
	err         error
}

func (c *winCheckpoint) Consistency() string { return c.consistency }
func (c *winCheckpoint) Disks() []Disk       { return c.disks }
func (c *winCheckpoint) Open(d Disk) (DiskReader, error) {
	return openDisk(d.Path)
}

func (c *winCheckpoint) Release(ctx context.Context) error {
	c.once.Do(func() {
		c.err = ps(ctx, removeScript(c.id), nil)
		if c.err == nil {
			c.h.forget(c.id)
		}
	})
	return c.err
}

// ---------- reading a virtual disk ----------

var (
	virtdisk                       = windows.NewLazySystemDLL("virtdisk.dll")
	procOpenVirtualDisk            = virtdisk.NewProc("OpenVirtualDisk")
	procAttachVirtualDisk          = virtdisk.NewProc("AttachVirtualDisk")
	procDetachVirtualDisk          = virtdisk.NewProc("DetachVirtualDisk")
	procGetVirtualDiskPhysicalPath = virtdisk.NewProc("GetVirtualDiskPhysicalPath")
)

type virtualStorageType struct {
	DeviceID uint32
	VendorID windows.GUID
}

type openParamsV2 struct {
	Version        uint32
	GetInfoOnly    int32
	ReadOnly       int32
	ResiliencyGUID windows.GUID
}

type attachParamsV1 struct {
	Version  uint32
	Reserved uint32
}

const (
	attachReadOnly         = 0x1
	attachNoDriveLetter    = 0x2
	ioctlDiskGetLengthInfo = 0x7405c
)

type rawDisk struct {
	vhd  windows.Handle
	f    *os.File
	size int64
}

// openDisk attaches a VHD(X) read-only, without drive letters, and opens
// the resulting disk device. Parent disks of a differencing disk are
// resolved by Windows.
func openDisk(path string) (*rawDisk, error) {
	p, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return nil, err
	}
	var vst virtualStorageType // unknown device and vendor: taken from the file
	op := openParamsV2{Version: 2, ReadOnly: 1}
	var h windows.Handle
	if r, _, _ := procOpenVirtualDisk.Call(uintptr(unsafe.Pointer(&vst)), uintptr(unsafe.Pointer(p)), 0, 0,
		uintptr(unsafe.Pointer(&op)), uintptr(unsafe.Pointer(&h))); r != 0 {
		return nil, fmt.Errorf("%s öffnen: %w", path, syscall.Errno(r))
	}
	ap := attachParamsV1{Version: 1}
	if r, _, _ := procAttachVirtualDisk.Call(uintptr(h), 0, attachReadOnly|attachNoDriveLetter, 0,
		uintptr(unsafe.Pointer(&ap)), 0); r != 0 {
		windows.CloseHandle(h)
		return nil, fmt.Errorf("%s einbinden: %w", path, syscall.Errno(r))
	}
	d := &rawDisk{vhd: h}
	fail := func(err error) (*rawDisk, error) {
		d.Close()
		return nil, err
	}

	// the disk device appears shortly after the attach
	var phys string
	for i := 0; ; i++ {
		buf := make([]uint16, 512)
		n := uint32(len(buf) * 2)
		r, _, _ := procGetVirtualDiskPhysicalPath.Call(uintptr(h), uintptr(unsafe.Pointer(&n)), uintptr(unsafe.Pointer(&buf[0])))
		if r == 0 {
			phys = windows.UTF16ToString(buf)
			break
		}
		if i == 50 {
			return fail(fmt.Errorf("%s: Datenträger nicht gefunden: %w", path, syscall.Errno(r)))
		}
		time.Sleep(100 * time.Millisecond)
	}
	pp, _ := windows.UTF16PtrFromString(phys)
	var fh windows.Handle
	for i := 0; ; i++ {
		fh, err = windows.CreateFile(pp, windows.GENERIC_READ, windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE,
			nil, windows.OPEN_EXISTING, 0, 0)
		if err == nil {
			break
		}
		if i == 50 {
			return fail(fmt.Errorf("%s öffnen: %w", phys, err))
		}
		time.Sleep(100 * time.Millisecond)
	}
	d.f = os.NewFile(uintptr(fh), phys)
	var size int64
	var ret uint32
	if err := windows.DeviceIoControl(fh, ioctlDiskGetLengthInfo, nil, 0, (*byte)(unsafe.Pointer(&size)),
		uint32(unsafe.Sizeof(size)), &ret, nil); err != nil {
		return fail(fmt.Errorf("%s: Größe: %w", phys, err))
	}
	d.size = size
	return d, nil
}

func (d *rawDisk) Size() int64 { return d.size }

func (d *rawDisk) ReadAt(b []byte, off int64) (int, error) { return d.f.ReadAt(b, off) }

func (d *rawDisk) Close() error {
	if d.f != nil {
		d.f.Close()
		d.f = nil
	}
	if d.vhd != 0 {
		procDetachVirtualDisk.Call(uintptr(d.vhd), 0, 0)
		windows.CloseHandle(d.vhd)
		d.vhd = 0
	}
	return nil
}
