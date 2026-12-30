//! Hyper-V: Sichert VMs über Prüfpunkte und legt neue an.
//!
//! Ein Prüfpunkt für Sicherungen lässt die VM in neue differenzierende
//! Platten schreiben, die bisherigen ändern sich nicht mehr. Windows-Gäste
//! schreiben vorher über VSS ihre Anwendungen fest. Ist er wieder weg, führt
//! Hyper-V die Platten im laufenden Betrieb zusammen.

mod build;

use crate::report::Report;
use crate::say;
use crate::system::{self, powershell, powershell_json, quote};
use crate::target::{Csv, Info, Memory, Storage};
use crate::upload::lock;
use crate::vm::{Checkpoint, DiskReader, Host, Vm, VmDisk};
use anyhow::{Context, Result, ensure};
use bastion_core::model::nullable;
use bastion_windows::disk::Virtual;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const PRELUDE: &str = r#"Import-Module Hyper-V
$ns = 'root\virtualization\v2'
function Wait-HvJob($r, $what) {
  if ($r.ReturnValue -eq 4096) {
    $job = [wmi]$r.Job
    while ($job.JobState -in 2,3,4) { Start-Sleep -Milliseconds 500; $job = [wmi]$r.Job }
    if ($job.JobState -ne 7) { throw "${what}: $($job.ErrorDescription) (Code $($job.ErrorCode))" }
  } elseif ($r.ReturnValue -ne 0) { throw "${what}: Hyper-V-Fehlercode $($r.ReturnValue)" }
}
function Remove-HvCheckpoint($cpid) {
  $s = Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSettingData -Filter "InstanceID='Microsoft:$cpid'"
  if ($s) {
    $svc = Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSnapshotService
    Wait-HvJob ($svc.DestroySnapshot($s)) 'Checkpoint entfernen'
  }
}
"#;

fn ps(script: &str) -> Result<()> {
    powershell(&format!("{PRELUDE}{script}")).map(drop)
}

fn ask<T: DeserializeOwned>(script: &str) -> Result<T> {
    powershell_json(&format!("{PRELUDE}{script}"))
}

const GLANCE: &str = r#"
$all = Get-WmiObject -Namespace $ns -Query 'SELECT Name,ElementName,EnabledState FROM Msvm_ComputerSystem'
ConvertTo-Json -InputObject "$($all | ForEach-Object { "$($_.Name) $($_.EnabledState) $($_.ElementName)" } | Sort-Object)" -Compress
"#;

/// Den Namen des Betriebssystems meldet der Gast über die Integrationsdienste.
const LIST: &str = r#"
$names = @{}
Get-WmiObject -Namespace $ns -Class Msvm_KvpExchangeComponent -ErrorAction SilentlyContinue | ForEach-Object {
  foreach ($x in $_.GuestIntrinsicExchangeItems) {
    if ($x -match '<PROPERTY NAME="Name"[^>]*><VALUE>OSName</VALUE>') {
      $names[$_.SystemName] = "$((([xml]$x).INSTANCE.PROPERTY | Where-Object NAME -eq 'Data').VALUE)"
    }
  }
}
$out = @(Get-VM | ForEach-Object {
  $vm = $_
  $fw = $null; $sec = $null
  if ($vm.Generation -eq 2) { $fw = Get-VMFirmware -VM $vm; $sec = Get-VMSecurity -VM $vm }
  [pscustomobject]@{
    id = $vm.Id.Guid; name = $vm.Name; state = "$($vm.State)"; generation = $vm.Generation
    os_name = "$($names[$vm.Id.Guid])"
    version = "$($vm.Version)"; path = $vm.Path
    cpus = $vm.ProcessorCount; memory_startup = $vm.MemoryStartup; dynamic_memory = $vm.DynamicMemoryEnabled
    memory_minimum = $vm.MemoryMinimum; memory_maximum = $vm.MemoryMaximum
    secure_boot = [bool]($fw -and "$($fw.SecureBoot)" -eq 'On'); secure_boot_template = "$($fw.SecureBootTemplate)"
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
"#;

/// Der neue Prüfpunkt steht in der Aufgabe von Hyper-V, `Get-VMSnapshot` kennt
/// ihn erst etwas später.
const CHECKPOINT: &str = r#"
$vm = Get-WmiObject -Namespace $ns -Class Msvm_ComputerSystem -Filter "Name='$id'"
if (-not $vm) { throw 'VM nicht gefunden' }
$svc = Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSnapshotService
$running = $vm.EnabledState -eq 2
$consistency = if ($running) { 'crash' } else { 'offline' }
$levels = if ($running) { 1, 2 } else { 2 }
$snap = $null; $err = $null; $notes = @()
foreach ($lvl in $levels) {
  $set = ([wmiclass]"\\.\${ns}:Msvm_VirtualSystemSnapshotSettingData").CreateInstance()
  $set.ConsistencyLevel = $lvl            # 1 = Anwendungen, 2 = wie nach einem Absturz
  $set.IgnoreNonSnapshottableDisks = $true
  $set.GuestBackupType = 2                # Protokolle der Anwendungen im Gast bleiben unberührt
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
[pscustomobject]@{ id = $cpid; name = $snap.ElementName; consistency = $consistency; notes = @($notes); disks = @($disks) } |
  ConvertTo-Json -Depth 4 -Compress
"#;

const INVENTORY: &str = r#"
$r = @{switches=@(Get-VMSwitch | ForEach-Object { $_.Name }); path=(Get-VMHost).VirtualMachinePath}
$r.drives = @(Get-Volume | Where-Object { $_.DriveLetter -and "$($_.DriveType)" -eq 'Fixed' -and "$($_.FileSystemType)" -in 'NTFS','ReFS' } |
  Sort-Object DriveLetter | ForEach-Object { @{name="$($_.DriveLetter):"; type="$($_.FileSystemType)"; free=[long]$_.SizeRemaining} })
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
"#;

/// Ein Prüfpunkt in Arbeit. Bleibt er nach einem Absturz übrig, entfernt ihn
/// die nächste Sicherung: Sonst wüchse die Kette der Platten immer weiter.
#[derive(Serialize, Deserialize, Clone)]
struct Record {
    vm: String,
    id: String,
    name: String,
}

pub struct HyperV {
    records: Mutex<PathBuf>,
}

impl HyperV {
    /// `None`: Auf diesem Rechner gibt es kein Hyper-V.
    pub fn here() -> Option<Self> {
        let root = std::env::var_os("SystemRoot")?;
        let there = Path::new(&root).join("System32\\vmms.exe").exists();
        there.then(|| Self { records: Mutex::new(system::state_dir().join("hyperv-checkpoints.json")) })
    }

    fn records(&self) -> Vec<Record> {
        fs::read(&*lock(&self.records)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn change(&self, f: impl FnOnce(&mut Vec<Record>)) -> Result<()> {
        let mut all = self.records();
        f(&mut all);
        system::write_private(&lock(&self.records), &serde_json::to_vec(&all)?)
    }

    fn remove(&self, id: &str) -> Result<()> {
        ps(&format!("Remove-HvCheckpoint {}", quote(id)))?;
        self.change(|all| all.retain(|r| r.id != id))
    }

    fn inventory() -> Result<Info> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Raw {
            #[serde(deserialize_with = "nullable")]
            switches: Vec<String>,
            path: String,
            #[serde(deserialize_with = "nullable")]
            drives: Vec<Storage>,
            cluster: String,
            #[serde(deserialize_with = "nullable")]
            csvs: Vec<Csv>,
            cluster_error: String,
        }
        let r: Raw = ask(INVENTORY).context("Hyper-V-Host abfragen")?;
        Ok(Info {
            kind: "hyperv",
            boot_test: true,
            image_boot_test: true,
            image_vm: true,
            switches: r.switches,
            storages: places(&r.path, r.drives),
            path: r.path,
            cluster: r.cluster,
            csvs: r.csvs,
            cluster_error: r.cluster_error,
            memory: memory(),
            ..Info::default()
        })
    }
}

const RESERVE: i64 = 1 << 30;

fn memory() -> Option<Memory> {
    // Etwas Luft, der Wert schwankt
    let most = (bastion_windows::system::hyperv_memory()? as i64 - (128 << 20)).max(0);
    Some(Memory { total: bastion_windows::system::memory() as i64, most })
}

/// Hyper-V startet eine VM nur, wenn ihr Arbeitsspeicher frei ist.
fn check_memory(ram: i64) -> Result<()> {
    let Some(Memory { total, most }) = memory() else { return Ok(()) };
    ensure!(
        ram <= most,
        "zu wenig Arbeitsspeicher auf dem Hyper-V-Host: die VM braucht {}, möglich sind höchstens {} von {}. \
         Arbeitsspeicher der VM verringern oder andere VMs auf dem Host stoppen",
        bastion_core::memory(ram),
        bastion_core::memory(most),
        bastion_core::memory(total)
    );
    Ok(())
}

/// Ordner für neue VMs, je Laufwerk einer. Der im Hyper-V-Manager
/// eingestellte steht vorn.
fn places(default: &str, drives: Vec<Storage>) -> Vec<Storage> {
    let default = default.trim_end_matches('\\');
    let own = |d: &Storage| default.get(..2).is_some_and(|x| x.eq_ignore_ascii_case(&d.name));
    let mut all: Vec<_> = drives
        .into_iter()
        .map(|d| (own(&d), d))
        .map(|(own, d)| Storage { name: if own { default.into() } else { d.name + "\\Hyper-V" }, ..d })
        .collect();
    all.sort_by_key(|d| d.name != default);
    if !default.is_empty() && all.first().is_none_or(|d| d.name != default) {
        all.insert(0, Storage { name: default.into(), ..Storage::default() }); // etwa eine Freigabe
    }
    all
}

impl Host for HyperV {
    fn list(&self) -> Result<Vec<Vm>> {
        ask(LIST).context("VMs auflisten")
    }

    fn glance(&self) -> Option<Result<String>> {
        Some(ask(GLANCE).context("VMs abfragen"))
    }

    fn checkpoint<'a>(&'a self, vm: &Vm, rep: &Report) -> Result<Box<dyn Checkpoint + 'a>> {
        #[derive(Deserialize)]
        struct Made {
            id: String,
            name: String,
            consistency: String,
            #[serde(default, deserialize_with = "nullable")]
            notes: Vec<String>,
            #[serde(default, deserialize_with = "nullable")]
            disks: Vec<VmDisk>,
        }
        for r in self.records().iter().filter(|r| r.vm == vm.id) {
            say!(rep, "VM {}: entferne übrig gebliebenen Checkpoint {}", vm.name, r.name);
            if let Err(e) = self.remove(&r.id) {
                say!(rep, "VM {}: alter Checkpoint nicht entfernt: {e:#}", vm.name);
            }
        }
        let m: Made = ask(&format!("$id = {}\n{CHECKPOINT}", quote(&vm.id)))?;
        let kept = self.change(|all| all.push(Record { vm: vm.id.clone(), id: m.id.clone(), name: m.name }));
        let mut c = Frozen { host: self, id: Some(m.id), consistency: m.consistency, disks: m.disks };
        if let Err(e) = kept {
            c.release()?;
            return Err(e.context("Checkpoint vormerken"));
        }
        for n in m.notes {
            say!(rep, "VM {}: {n}", vm.name);
        }
        Ok(Box::new(c))
    }
}

struct Frozen<'a> {
    host: &'a HyperV,
    id: Option<String>,
    consistency: String,
    disks: Vec<VmDisk>,
}

impl Checkpoint for Frozen<'_> {
    fn consistency(&self) -> &'static str {
        match &*self.consistency {
            "application" => "application",
            "offline" => "offline",
            _ => "crash",
        }
    }

    fn disks(&self) -> &[VmDisk] {
        &self.disks
    }

    fn open(&mut self, d: &VmDisk) -> Result<Box<dyn DiskReader>> {
        Ok(Box::new(Virtual::open(Path::new(&d.path)).with_context(|| format!("{} einbinden", d.path))?))
    }

    fn release(&mut self) -> Result<()> {
        if let Some(id) = &self.id {
            self.host.remove(id)?;
            self.id = None;
        }
        Ok(())
    }
}

impl DiskReader for Virtual {
    fn size(&self) -> u64 {
        self.size()
    }

    fn read_at(&mut self, b: &mut [u8], at: u64) -> Result<()> {
        Ok((*self).read_at(b, at)?)
    }
}
