package hyperv

import (
	"context"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"time"
)

const inventoryScript = `
$r = @{kind='hyperv'; image_vm=$true; switches=@(Get-VMSwitch | ForEach-Object { $_.Name }); path=(Get-VMHost).VirtualMachinePath}
if (Get-Service ClusSvc -ErrorAction SilentlyContinue) {
  try {
    Import-Module FailoverClusters
    $r.cluster = (Get-Cluster).Name
    if ((Get-ClusterNode -Name $env:COMPUTERNAME).State -ne 'Up') { throw 'Clusterknoten nicht aktiv' }
    $r.csvs = @(foreach ($c in Get-ClusterSharedVolume) {
      $v = $c.SharedVolumeInfo
      if ($c.Id -and $c.State -eq 'Online' -and @($v).Count -eq 1 -and !$v.Partition.IsPartitionFaulted -and $v.FriendlyVolumeName) {
        @{id=[string]$c.Id; path=$v.FriendlyVolumeName; free=[long]$v.Partition.FreeSpace}
      }
    })
  } catch { $r.cluster_error = $_.Exception.Message; $r.csvs=@() }
}
$r | ConvertTo-Json -Depth 4 -Compress
`

func clusterPath(ctx context.Context, vm VM, opt RestoreOptions) (string, error) {
	info, err := (winTarget{}).Info(ctx)
	if err != nil {
		return "", err
	}
	if opt.Cluster == "" || opt.Cluster != info.Cluster || opt.CSV == "" || opt.Path != "" || info.ClusterError != "" {
		return "", fmt.Errorf("Cluster nicht verfügbar: %s", info.ClusterError)
	}
	var path string
	for _, csv := range info.CSVs {
		if csv.ID != opt.CSV {
			continue
		}
		need := int64(1<<30) + vm.MemoryStartup
		for _, d := range vm.Disks {
			need += d.Size
		}
		if csv.Free < need {
			return "", fmt.Errorf("CSV hat %d MiB frei, benötigt %d MiB einschließlich Reserve", csv.Free>>20, need>>20)
		}
		path = filepath.Join(csv.Path, "VMs")
	}
	if path == "" {
		return "", fmt.Errorf("CSV nicht mehr verfügbar")
	}
	err = ps(ctx, fmt.Sprintf(`
Import-Module FailoverClusters
$name = %s
if (Get-ClusterGroup | Where-Object { $_.Name -eq $name }) { throw 'Clusterrolle existiert bereits' }
if (Get-ClusterResource | Where-Object { $_.ResourceType -eq 'Virtual Machine' } | Get-ClusterParameter -Name VmName -ErrorAction SilentlyContinue | Where-Object { $_.Value -eq $name }) { throw 'VM existiert im Cluster' }
if (%s -and !(Get-VMSwitch | Where-Object Name -eq %s)) { throw 'Wiederherstellungs-Switch fehlt' }
`, psq(opt.Name), psq(opt.RecoverySwitch), psq(opt.RecoverySwitch)), nil)
	return path, err
}

// BootRescue leaves the destination VHDXs blank. Only the small ticket disk is formatted here.
func (b *winBuild) BootRescue(ctx context.Context, iso io.Reader, ticket []byte) error {
	if b.opt.RecoverySwitch == "" {
		return fmt.Errorf("Wiederherstellungsnetz fehlt")
	}
	dir := filepath.Join(b.dir, "BastionRescue")
	if err := os.Mkdir(dir, 0700); err != nil {
		return err
	}
	file, err := os.OpenFile(filepath.Join(dir, "boot.iso"), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return err
	}
	_, err = io.Copy(file, iso)
	closeErr := file.Close()
	if err != nil {
		return err
	}
	if closeErr != nil {
		return closeErr
	}
	if err := os.WriteFile(filepath.Join(dir, "ticket.json"), ticket, 0600); err != nil {
		return err
	}
	for _, d := range b.vm.Disks {
		path := filepath.Join(b.dir, "Virtual Hard Disks", b.vhdxName(d))
		if err := os.MkdirAll(filepath.Dir(path), 0755); err != nil {
			return err
		}
		if err := ps(ctx, fmt.Sprintf("New-VHD -Path %s -SizeBytes %d -Dynamic -BlockSizeBytes 1MB | Out-Null", psq(path), d.Size), nil); err != nil {
			return err
		}
		b.files[d.Path] = path
	}
	if err := b.createVM(ctx); err != nil {
		return err
	}
	return ps(ctx, "$dir = "+psq(dir)+"\n$vm = Get-VM -Id "+psq(b.id)+"\n$sw = "+psq(b.opt.RecoverySwitch)+`
Set-VM -VM $vm -AutomaticStartAction Nothing
$seed = Join-Path $dir 'seed.vhdx'
New-VHD -Path $seed -SizeBytes 128MB -Dynamic | Out-Null
try {
  $disk = Mount-VHD -Path $seed -NoDriveLetter -Passthru | Get-Disk
  if (@($disk).Count -ne 1 -or $disk.Size -ne 128MB -or $disk.Number -ne (Get-VHD -Path $seed).DiskNumber) { throw 'Ungültige Ticketplatte' }
  if ($disk.IsOffline) { Set-Disk -InputObject $disk -IsOffline $false }
  if ((Get-Disk -Number $disk.Number).PartitionStyle -ne 'RAW') { throw 'Ticketplatte nicht leer' }
  Initialize-Disk -Number $disk.Number -PartitionStyle MBR
  $part = New-Partition -DiskNumber $disk.Number -UseMaximumSize -AssignDriveLetter
  Format-Volume -Partition $part -FileSystem FAT32 -Confirm:$false | Out-Null
  $root = "$($part.DriveLetter):\"
  if ([string]$part.DriveLetter -notmatch '^[A-Za-z]$') { throw 'Kein Laufwerksbuchstabe für Rettungsticket' }
  Copy-Item -LiteralPath (Join-Path $dir 'ticket.json') -Destination (Join-Path $root 'bastion-vm.json')
} finally { Dismount-VHD -Path $seed }
Remove-Item -LiteralPath (Join-Path $dir 'ticket.json')
if (!(Get-VMScsiController -VM $vm)) { Add-VMScsiController -VM $vm }
Add-VMHardDiskDrive -VM $vm -Path $seed -ControllerType SCSI -ControllerNumber 0 -ControllerLocation 63
Add-VMNetworkAdapter -VM $vm -SwitchName $sw -Name BastionRescue
Get-VMDvdDrive -VM $vm | Remove-VMDvdDrive
$dvd = Add-VMDvdDrive -VM $vm -Path (Join-Path $dir 'boot.iso') -Passthru
if ($vm.Generation -eq 2) {
  Set-VMFirmware -VM $vm -BootOrder $dvd -EnableSecureBoot Off
} else { Set-VMBios -VM $vm -StartupOrder CD,IDE,LegacyNetworkAdapter,Floppy }
Start-VM -VM $vm
`, nil)
}

// GuestStopped reports that the VM is off.
func (b *winBuild) GuestStopped(ctx context.Context) (bool, error) {
	var r struct {
		Off bool `json:"off"`
	}
	err := ps(ctx, "[pscustomobject]@{ off = (Get-VM -Id "+psq(b.id)+").State -eq 'Off' } | ConvertTo-Json -Compress", &r)
	return r.Off, err
}

func (b *winBuild) finishGuest(ctx context.Context) error {
	wait, cancel := context.WithTimeout(ctx, 3*time.Minute)
	defer cancel()
	err := ps(wait, "$id = "+psq(b.id)+"\n$sw = "+psq(b.opt.Network)+"\n$test = $"+fmt.Sprint(b.opt.TestOnly)+`
while (($vm = Get-VM -Id $id).State -ne 'Off') { Start-Sleep 2 }
Get-VMNetworkAdapter -VM $vm | Remove-VMNetworkAdapter
Get-VMDvdDrive -VM $vm | Remove-VMDvdDrive
Get-VMHardDiskDrive -VM $vm -ControllerType SCSI -ControllerNumber 0 -ControllerLocation 63 | Remove-VMHardDiskDrive
if ($vm.Generation -eq 2) {
  $boot = Get-VMHardDiskDrive -VM $vm -ControllerType SCSI -ControllerNumber 0 -ControllerLocation 0
  Set-VMFirmware -VM $vm -BootOrder $boot
} else { Set-VMBios -VM $vm -StartupOrder IDE,CD,LegacyNetworkAdapter,Floppy }
if (!$test) { if ($sw) { Add-VMNetworkAdapter -VM $vm -SwitchName $sw } else { Add-VMNetworkAdapter -VM $vm } }
`, nil)
	if err != nil {
		return fmt.Errorf("Rettungsmedium entfernen: %w", err)
	}
	return os.RemoveAll(filepath.Join(b.dir, "BastionRescue"))
}

func (b *winBuild) register(ctx context.Context) error {
	return ps(ctx, "$id = "+psq(b.id)+"\n$cluster = "+psq(b.opt.Cluster)+"\n$start = $"+fmt.Sprint(b.opt.Start)+`
Import-Module FailoverClusters
if ((Get-Cluster).Name -ne $cluster) { throw 'Cluster hat sich geändert' }
$vm = Get-VM -Id $id
$role = Add-ClusterVirtualMachineRole -VMId $vm.Id -Name $vm.Name
if (!$role -or !(Get-ClusterGroup -VMId $vm.Id)) { throw 'Clusterregistrierung fehlgeschlagen' }
if ($start) {
  Start-ClusterGroup -InputObject $role -Wait 120 | Out-Null
  if ((Get-ClusterGroup -VMId $vm.Id).State -ne 'Online') { throw 'Clusterrolle nicht online' }
}
elseif ((Get-VM -Id $id).State -ne 'Off') { Stop-ClusterGroup -InputObject $role -Wait 120 | Out-Null }
`, nil)
}
