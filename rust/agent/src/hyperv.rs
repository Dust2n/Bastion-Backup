//! Hyper-V: Sichert VMs über Prüfpunkte und legt neue an.
//!
//! Ein Prüfpunkt für Sicherungen lässt die VM in neue differenzierende
//! Platten schreiben, die bisherigen ändern sich nicht mehr. Windows-Gäste
//! schreiben vorher über VSS ihre Anwendungen fest. Ist er wieder weg, führt
//! Hyper-V die Platten im laufenden Betrieb zusammen.

mod build;

use crate::report::{Log, Report};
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
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;

const PRELUDE: &str = r#"Import-Module Hyper-V
$ns = 'root\virtualization\v2'
function Wait-HvJob($r, $what) {
  if ($r.ReturnValue -eq 4096) {
    $job = [wmi]$r.Job
    while ($job.JobState -in 2,3,4) { Start-Sleep -Milliseconds 500; $job = [wmi]$r.Job }
    if ($job.JobState -ne 7) { throw "${what}: $($job.ErrorDescription) (Code $($job.ErrorCode))" }
  } elseif ($r.ReturnValue -ne 0) { throw "${what}: Hyper-V-Fehlercode $($r.ReturnValue)" }
}
function Remove-HvCheckpoint($cpid, $vmid) {
  $s = Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSettingData -Filter "InstanceID='Microsoft:$cpid'"
  if ($s) {
    $svc = Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSnapshotService
    Wait-HvJob ($svc.DestroySnapshot($s)) 'Checkpoint entfernen'
  } elseif (-not (Get-WmiObject -Namespace $ns -Class Msvm_ComputerSystem -Filter "Name='$vmid'")) {
    # Ein Host kennt nur seine eigenen VMs: Nicht gefunden heißt hier nicht entfernt
    throw 'die VM ist inzwischen auf einem anderen Host, der Bastion-Agent dort entfernt ihn'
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
$other = @(Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSettingData -Filter "VirtualSystemIdentifier='$id' AND VirtualSystemType='Microsoft:Hyper-V:Snapshot:Recovery'" |
  ForEach-Object { "$($_.ElementName)" })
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
  try { Remove-HvCheckpoint $cpid $id } catch {}
  throw $e
}
[pscustomobject]@{ id = $cpid; name = $snap.ElementName; consistency = $consistency; notes = @($notes); other = $other; disks = @($disks) } |
  ConvertTo-Json -Depth 4 -Compress
"#;

const INVENTORY: &str = r#"
$r = @{switches=@(Get-VMSwitch | ForEach-Object { $_.Name }); path=(Get-VMHost).VirtualMachinePath}
# Get-Volume nennt in einem Cluster mit S2D auch die Laufwerke der anderen Knoten
$r.drives = @([IO.DriveInfo]::GetDrives() | Where-Object { "$($_.DriveType)" -eq 'Fixed' -and $_.IsReady -and $_.DriveFormat -in 'NTFS','ReFS' } |
  Sort-Object Name | ForEach-Object { @{name=$_.Name.Substring(0, 2); type=$_.DriveFormat; free=[long]$_.TotalFreeSpace} })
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

/// Ein Prüfpunkt in Arbeit. Bleibt er nach einem Absturz übrig, wird er später
/// entfernt: Sonst wüchse die Kette der Platten immer weiter.
#[derive(Serialize, Deserialize, Clone)]
struct Record {
    vm: String,
    id: String,
    name: String,
}

const NOTE: &str = "bastion-checkpoint-";

/// Derselbe Vermerk neben den Platten der VM. Zieht sie im Cluster um, findet
/// ihn dort der Agent des neuen Hosts. Solange das Backup läuft, ist die Datei
/// für alle anderen gesperrt, auch von anderen Knoten aus. Lässt sie sich
/// öffnen, liest niemand mehr und der Prüfpunkt ist übrig geblieben.
struct Note {
    path: PathBuf,
    file: File,
}

impl Note {
    fn write(r: &Record, disks: &[VmDisk]) -> Result<Self> {
        let dir = disks.first().and_then(|d| Path::new(&d.path).parent()).context("die VM hat keine Platte")?;
        let path = dir.join(format!("{NOTE}{}.json", r.id));
        let mut file = OpenOptions::new().write(true).create_new(true).share_mode(0).open(&path)?;
        file.write_all(&serde_json::to_vec(r)?)?;
        file.sync_all()?;
        Ok(Self { path, file })
    }

    fn delete(self) {
        drop(self.file);
        let _ = fs::remove_file(self.path);
    }

    /// Was von einer VM übrig ist, für alle anderen gesperrt.
    fn left(vm: &Vm) -> Vec<(Self, Record)> {
        let dirs: BTreeSet<_> = vm.disks.iter().filter_map(|d| Path::new(&d.path).parent()).filter(|d| d.is_absolute()).collect();
        let files = dirs.into_iter().filter_map(|d| fs::read_dir(d).ok()).flatten().flatten();
        let named = files.filter(|f| f.file_name().to_string_lossy().starts_with(NOTE));
        named
            .filter_map(|f| {
                let mut file = OpenOptions::new().read(true).share_mode(0).open(f.path()).ok()?;
                let mut b = vec![];
                file.read_to_end(&mut b).ok()?;
                let r: Record = serde_json::from_slice(&b).ok()?;
                (r.vm == vm.id).then(|| (Self { path: f.path(), file }, r))
            })
            .collect()
    }
}

/// Ein Prüfpunkt nach dem anderen, Aufräumen und Sichern nie zugleich.
static BUSY: Mutex<()> = Mutex::new(());

fn drop_checkpoint(r: &Record) -> Result<()> {
    let guid = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    ensure!(guid(&r.id) && guid(&r.vm), "ungültiger Vermerk"); // steht vielleicht auf einer Freigabe
    ps(&format!("Remove-HvCheckpoint {} {}", quote(&r.id), quote(&r.vm)))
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

    fn remove(&self, r: &Record) -> Result<()> {
        drop_checkpoint(r)?;
        self.change(|all| all.retain(|x| x.id != r.id))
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
        let mut storages = places(&r.path, r.drives);
        // Ein Ordner im Cluster liegt auf einem eigenen Datenträger
        if let Some(d) = storages.first_mut().filter(|d| d.kind.is_empty() && !d.name.starts_with(r"\\")) {
            d.free = bastion_windows::file::space(Path::new(&d.name)).map_or(0, |(_, free)| free as i64);
        }
        Ok(Info {
            kind: "hyperv",
            boot_test: true,
            image_boot_test: true,
            image_vm: true,
            switches: r.switches,
            storages,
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
    let shared = default.to_lowercase().contains(r"\clusterstorage\");
    let own = |d: &Storage| !shared && default.get(..2).is_some_and(|x| x.eq_ignore_ascii_case(&d.name));
    let mut all: Vec<_> = drives
        .into_iter()
        .map(|d| (own(&d), d))
        .map(|(own, d)| Storage { name: if own { default.into() } else { d.name + "\\Hyper-V" }, ..d })
        .collect();
    all.sort_by_key(|d| d.name != default);
    if !default.is_empty() && all.first().is_none_or(|d| d.name != default) {
        all.insert(0, Storage { name: default.into(), ..Storage::default() }); // Freigabe oder CSV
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

    /// Entfernt, was ein abgebrochenes Backup oder eines von einem anderen Host
    /// übrig ließ. Das kann dauern, der Agent meldet sich so lange weiter.
    fn tidy(&self, vms: &[Vm], log: &Log) {
        let left: Vec<_> = vms.iter().flat_map(|vm| Note::left(vm).into_iter().map(|(n, r)| (vm.name.clone(), n, r))).collect();
        if left.is_empty() {
            return;
        }
        let log = log.clone();
        thread::spawn(move || {
            let _one = lock(&BUSY);
            for (vm, note, r) in left {
                match drop_checkpoint(&r) {
                    Ok(()) => {
                        log.line(&format!("VM {vm}: übrig gebliebenen Checkpoint {} entfernt", r.name));
                        note.delete();
                    }
                    Err(e) => log.line(&format!("VM {vm}: übrig gebliebener Checkpoint {} nicht entfernt: {e:#}", r.name)),
                }
            }
        });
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
            /// Prüfpunkte anderer Backups, die es vorher schon gab.
            #[serde(default, deserialize_with = "nullable")]
            other: Vec<String>,
        }
        let one = lock(&BUSY);
        let mut old: Vec<(Option<Note>, Record)> = Note::left(vm).into_iter().map(|(n, r)| (Some(n), r)).collect();
        for r in self.records().into_iter().filter(|r| r.vm == vm.id) {
            if !old.iter().any(|(_, o)| o.id == r.id) {
                old.push((None, r));
            }
        }
        for (note, r) in old {
            say!(rep, "VM {}: entferne übrig gebliebenen Checkpoint {}", vm.name, r.name);
            match self.remove(&r) {
                Ok(()) => note.into_iter().for_each(Note::delete),
                Err(e) => say!(rep, "VM {}: alter Checkpoint nicht entfernt: {e:#}", vm.name),
            }
        }
        let m: Made = ask(&format!("$id = {}\n{CHECKPOINT}", quote(&vm.id)))?;
        let record = Record { vm: vm.id.clone(), id: m.id, name: m.name };
        let kept = self.change(|all| all.push(record.clone()));
        let note = Note::write(&record, &m.disks);
        if let Err(e) = &note {
            say!(rep, "VM {}: Vermerk neben den Platten nicht möglich: {e:#}", vm.name);
        }
        let mut c =
            Frozen { host: self, record: Some(record), note: note.ok(), consistency: m.consistency, disks: m.disks, other: m.other };
        drop(one); // `release` nimmt sie selbst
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
    record: Option<Record>,
    note: Option<Note>,
    consistency: String,
    disks: Vec<VmDisk>,
    other: Vec<String>,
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

    fn warning(&self) -> Option<String> {
        (!self.other.is_empty()).then(|| {
            format!(
                "hat noch Wiederherstellungsprüfpunkte eines anderen Backups: {}. Läuft gerade keines, bitte entfernen \
                 (Get-VMSnapshot -SnapshotType Recovery | Remove-VMSnapshot), sonst wachsen die Platten der VM weiter",
                self.other.join(", ")
            )
        })
    }

    fn open(&mut self, d: &VmDisk) -> Result<Box<dyn DiskReader>> {
        Ok(Box::new(Virtual::open(Path::new(&d.path)).with_context(|| format!("{} einbinden", d.path))?))
    }

    fn release(&mut self) -> Result<()> {
        let note = self.note.take(); // Geht es schief, ist sie ab jetzt frei
        if let Some(r) = &self.record {
            let _one = lock(&BUSY);
            self.host.remove(r)?;
            self.record = None;
            note.into_iter().for_each(Note::delete);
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
