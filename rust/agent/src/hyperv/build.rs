//! Legt VMs auf Hyper-V an.

use super::{HyperV, RESERVE, ask, check_memory, memory, ps};
use crate::report::{Log, Report};
use crate::system::{private_dir, quote};
use crate::target::{self, DiskWriter, Info, Memory, Options, Target};
use crate::upload::{Cancel, lock};
use crate::vm::{Vm, VmDisk};
use crate::{say, system};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::{hex, human, random, store};
use bastion_windows::file::{self, EXISTING, READ, SHARE_KEEP, WRITE, WRITE_THROUGH};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Legt die VM nach `$s` an.
const CREATE: &str = r"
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
foreach ($n in @($s.nics)) {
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
[pscustomobject]@{ id = $vm.Id.Guid } | ConvertTo-Json -Compress
";

/// Startet das Rettungssystem. Das Ticket liegt auf einer kleinen Platte.
const RESCUE: &str = r"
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
  if ([string]$part.DriveLetter -notmatch '^[A-Za-z]$') { throw 'Kein Laufwerksbuchstabe für Rettungsticket' }
  Copy-Item -LiteralPath (Join-Path $dir 'ticket.json') -Destination ($part.DriveLetter + ':\bastion-vm.json')
} finally { Dismount-VHD -Path $seed }
Remove-Item -LiteralPath (Join-Path $dir 'ticket.json')
if (!(Get-VMScsiController -VM $vm)) { Add-VMScsiController -VM $vm }
Add-VMHardDiskDrive -VM $vm -Path $seed -ControllerType SCSI -ControllerNumber 0 -ControllerLocation 63
$nic = Add-VMNetworkAdapter -VM $vm -SwitchName $sw -Name BastionRescue -Passthru
if ($vlan) { Set-VMNetworkAdapterVlan -VMNetworkAdapter $nic -Access -VlanId $vlan }
Get-VMDvdDrive -VM $vm | Remove-VMDvdDrive
$dvd = Add-VMDvdDrive -VM $vm -Path (Join-Path $dir 'boot.iso') -Passthru
if ($vm.Generation -eq 2) {
  Set-VMFirmware -VM $vm -BootOrder $dvd -EnableSecureBoot Off
} else { Set-VMBios -VM $vm -StartupOrder CD,IDE,LegacyNetworkAdapter,Floppy }
Start-VM -VM $vm
";

const AFTER_RESCUE: &str = r"
for ($i = 0; ($vm = Get-VM -Id $id).State -ne 'Off'; $i++) {
  if ($i -ge 90) { throw 'die VM schaltet sich nicht aus' }
  Start-Sleep 2
}
Get-VMNetworkAdapter -VM $vm | Remove-VMNetworkAdapter
Get-VMDvdDrive -VM $vm | Remove-VMDvdDrive
Get-VMHardDiskDrive -VM $vm -ControllerType SCSI -ControllerNumber 0 -ControllerLocation 63 | Remove-VMHardDiskDrive
if ($vm.Generation -eq 2) {
  $boot = Get-VMHardDiskDrive -VM $vm -ControllerType SCSI -ControllerNumber 0 -ControllerLocation 0
  Set-VMFirmware -VM $vm -BootOrder $boot
} else { Set-VMBios -VM $vm -StartupOrder IDE,CD,LegacyNetworkAdapter,Floppy }
if (!$test) {
  $nic = if ($sw) { Add-VMNetworkAdapter -VM $vm -SwitchName $sw -Passthru } else { Add-VMNetworkAdapter -VM $vm -Passthru }
  if ($sw -and $vlan) { Set-VMNetworkAdapterVlan -VMNetworkAdapter $nic -Access -VlanId $vlan }
}
";

const REGISTER: &str = r"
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
";

/// Entfernt nur die VM, die im eigenen Ordner liegt.
const REMOVE: &str = r"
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
foreach ($f in Get-ChildItem -LiteralPath $dir -Recurse -Filter *.vhdx) {
  if ((Get-VHD -Path $f.FullName).Attached) { Dismount-VHD -Path $f.FullName }
}
";

/// Darf das Zeichen in einem Namen stehen, der aus einer Sicherung stammt?
fn usable(c: char) -> bool {
    c.is_alphanumeric() || " ._-()+,&@#=~".contains(c)
}

fn check_name(n: &str) -> Result<()> {
    ensure!(!n.trim().is_empty(), "Name der VM fehlt");
    let device = n.split('.').next().unwrap_or(n).trim().to_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&&*device)
        || ["COM", "LPT"].iter().any(|p| device.strip_prefix(p).is_some_and(|r| r.chars().count() == 1 && r != "0"));
    let ok = n.chars().all(usable) && n.trim() == n && !n.ends_with('.') && n.len() <= 100 && !reserved;
    ensure!(ok, "Name {n:?} ist als VM-Name nicht möglich");
    Ok(())
}

/// Name für die neue Platte: `C:\VMs\db.vhdx` → `db`,
/// `local-lvm:vm-100-disk-1` → `vm-100-disk-1`
fn base_name(path: &str) -> String {
    let base = path.rsplit(['\\', '/', ':']).next().unwrap_or(path);
    let base = base.rsplit_once('.').map_or(base, |(b, _)| if b.is_empty() { base } else { b });
    let name: String = base.chars().map(|c| if usable(c) { c } else { '_' }).collect();
    let name = name.trim_matches([' ', '.']);
    if name.is_empty() { "disk".into() } else { name.into() }
}

/// Platten in Startreihenfolge. Eine VM der Generation 1 startet nur von IDE:
/// Ohne IDE-Platte kommt die erste dorthin.
fn placed(vm: &Vm) -> Vec<VmDisk> {
    let mut all = vm.boot_order();
    if vm.generation == 2 || all.iter().any(|d| d.controller.eq_ignore_ascii_case("IDE")) {
        return all;
    }
    for (i, d) in all.iter_mut().enumerate() {
        d.controller = if i == 0 { "IDE" } else { "SCSI" }.into();
        (d.controller_number, d.location) = (0, i.saturating_sub(1) as i64);
    }
    all
}

/// Bricht ab, wenn im Cluster schon etwas so heißt, und liefert den Ordner
/// für die VM.
fn cluster_path(vm: &Vm, opt: &Options) -> Result<String> {
    let info = HyperV::inventory()?;
    ensure!(
        !opt.cluster.is_empty() && opt.cluster == info.cluster && opt.path.is_empty() && info.cluster_error.is_empty(),
        "Cluster nicht verfügbar: {}",
        info.cluster_error
    );
    let csv = info.csvs.iter().find(|c| c.id == opt.csv).context("CSV nicht mehr verfügbar")?;
    let need = RESERVE + vm.memory_startup + vm.disks.iter().map(|d| d.size).sum::<i64>();
    ensure!(csv.free >= need, "CSV hat {} frei, benötigt {} einschließlich Reserve", human(csv.free), human(need));
    ps(&format!(
        "Import-Module FailoverClusters
$name = {}
if (Get-ClusterGroup | Where-Object {{ $_.Name -eq $name }}) {{ throw 'Clusterrolle existiert bereits' }}
if (Get-ClusterResource | Where-Object {{ $_.ResourceType -eq 'Virtual Machine' }} | Get-ClusterParameter -Name VmName -ErrorAction SilentlyContinue | Where-Object {{ $_.Value -eq $name }}) {{ throw 'VM existiert im Cluster' }}",
        quote(&opt.name)
    ))?;
    Ok(format!("{}\\VMs", csv.path))
}

impl Target for HyperV {
    fn info(&self) -> Result<Info> {
        Self::inventory()
    }

    fn memory(&self) -> Option<Memory> {
        memory()
    }

    fn tidy(&self, log: &Log) {
        // Vor dem ersten Auftrag gelesen: Alles darin stammt von früher
        let (all, log) = (unfinished(), log.clone());
        if !all.is_empty() {
            std::thread::spawn(move || tidy(all, &log));
        }
    }

    fn create<'a>(&'a self, vm: Vm, mut opt: Options, rep: &'a Report) -> Result<Box<dyn target::Build + 'a>> {
        #[derive(Deserialize)]
        struct Here {
            exists: bool,
            path: String,
            missing: String,
        }
        check_name(&opt.name)?;
        if !opt.cluster.is_empty() || !opt.csv.is_empty() {
            opt.path = cluster_path(&vm, &opt)?;
        }
        let r: Here = ask(&format!(
            "$path = {}
if (-not $path) {{ $path = (Get-VMHost).VirtualMachinePath }}
$there = @(Get-VMSwitch | ForEach-Object {{ $_.Name }})
$missing = @({}, {}) | Where-Object {{ $_ -and $there -notcontains $_ }} | Select-Object -First 1
[pscustomobject]@{{ exists = [bool](Get-VM | Where-Object Name -eq {}); path = $path; missing = \"$missing\" }} | ConvertTo-Json -Compress",
            quote(&opt.path),
            quote(&opt.network),
            quote(&opt.recovery_switch),
            quote(&opt.name)
        ))?;
        ensure!(!r.exists, "Auf diesem Host gibt es schon eine VM namens {}", opt.name);
        ensure!(r.missing.is_empty(), "Virtueller Switch {} nicht gefunden", r.missing);
        let base = PathBuf::from(&r.path);
        fs::create_dir_all(&base).with_context(|| r.path.clone())?;
        if opt.test {
            // Die Platten wachsen mit ihrem Inhalt
            let need: i64 = vm.disks.iter().map(|d| if d.data > 0 { d.data.min(d.size) } else { d.size }).sum();
            ensure!(need > 0, "Plattengröße fehlt");
            let (_, free) = file::space(&base)?;
            ensure!(free as i64 >= need + RESERVE, "Speicher für Testplatten einschließlich {} Reserve fehlt", human(RESERVE));
            check_memory(vm.memory_startup)?;
        } else if !opt.recovery_switch.is_empty() {
            check_memory(vm.memory_startup)?;
        } else if opt.start {
            // Die Daten kommen trotzdem zurück, die VM bleibt nur aus
            check_memory(vm.memory_startup).unwrap_or_else(|e| say!(rep, "Warnung: {e:#}"));
        }
        let dir = base.join(&opt.name);
        fs::create_dir(&dir).with_context(|| format!("neuer VM-Ordner {}", dir.display()))?;
        if vm.tpm {
            rep.log("Die VM hatte ein vTPM. Sein Schlüssel ist nicht im Backup, die neue VM bekommt ein neues vTPM: BitLocker im Gast fragt dann nach dem Wiederherstellungsschlüssel.");
        }
        let own = Unfinished::new(dir, opt.cluster.clone())?;
        Ok(Box::new(Build { vm, opt, rep, base, own, files: vec![] }))
    }
}

/// Was hier entsteht, bis es fertig ist. Geht dabei der Rechner aus, räumt der
/// Agent es nach dem nächsten Start weg.
#[derive(Serialize, Deserialize, Clone)]
struct Unfinished {
    dir: PathBuf,
    /// Leer, solange es keine VM gibt.
    id: String,
    cluster: String,
    /// Steht auch im Ordner. So trifft es nie einen, der später gleich heißt.
    mark: String,
}

const MARK: &str = ".bastion-unfertig";
static LIST: Mutex<()> = Mutex::new(());

fn list_path() -> PathBuf {
    system::state_dir().join("hyperv-vms.json")
}

fn unfinished() -> Vec<Unfinished> {
    fs::read(list_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

impl Unfinished {
    fn new(dir: PathBuf, cluster: String) -> Result<Self> {
        let u = Self { dir, id: String::new(), cluster, mark: hex(&random::<16>()?) };
        let kept = system::write_private(&u.dir.join(MARK), u.mark.as_bytes()).and_then(|()| u.save());
        if kept.is_err() {
            let _ = fs::remove_dir_all(&u.dir);
        }
        kept.context("neue VM vormerken")?;
        Ok(u)
    }

    fn change(&self, f: impl FnOnce(&mut Vec<Self>)) -> Result<()> {
        let _one = lock(&LIST);
        let mut all = unfinished();
        all.retain(|u| u.mark != self.mark);
        f(&mut all);
        system::write_private(&list_path(), &serde_json::to_vec(&all)?)
    }

    fn save(&self) -> Result<()> {
        self.change(|all| all.push(self.clone()))
    }

    fn done(&self) -> Result<()> {
        self.change(|_| ())?;
        // Ohne Eintrag stört sie nicht
        let _ = fs::remove_file(self.dir.join(MARK));
        Ok(())
    }

    /// Ist der Ordner noch der von damals?
    fn ours(&self) -> Result<bool> {
        match fs::read_to_string(self.dir.join(MARK)) {
            Ok(m) => Ok(m == self.mark),
            // Ein Laufwerk kann nach dem Start noch fehlen
            Err(e) if e.kind() == io::ErrorKind::NotFound && self.dir.parent().is_some_and(Path::exists) => Ok(false),
            Err(e) => Err(e).with_context(|| self.dir.display().to_string()),
        }
    }

    fn remove(&mut self) -> Result<()> {
        ps(&format!("$id = {}; $dir = {}; $cluster = {}\n{REMOVE}", quote(&self.id), at(&self.dir), quote(&self.cluster)))?;
        self.id.clear();
        self.save()?;
        // Hyper-V gibt die Dateien nicht immer sofort frei
        let end = Instant::now() + Duration::from_secs(10);
        while let Err(e) = self.empty() {
            if Instant::now() > end {
                return Err(e).with_context(|| self.dir.display().to_string());
            }
            sleep(Duration::from_millis(500));
        }
        self.done()
    }

    /// Löscht den Ordner, das Kennzeichen zuletzt.
    fn empty(&self) -> io::Result<()> {
        for e in fs::read_dir(&self.dir)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                fs::remove_dir_all(e.path())?;
            } else if e.file_name() != MARK {
                fs::remove_file(e.path())?;
            }
        }
        fs::remove_dir_all(&self.dir)
    }
}

/// Räumt weg, was ein früherer Lauf nicht fertig bekam. Direkt nach dem Start
/// des Rechners antwortet Hyper-V oft noch nicht.
fn tidy(mut all: Vec<Unfinished>, log: &Log) {
    for n in 0..10 {
        if n > 0 {
            sleep(Duration::from_secs(60));
        }
        all.retain_mut(|u| {
            let r = u.ours().and_then(|ours| if ours { u.remove().map(|()| true) } else { u.done().map(|()| false) });
            match &r {
                Ok(true) => log.line(&format!("Unfertige VM {} entfernt", u.dir.display())),
                Ok(false) => {}
                Err(e) if n == 0 || n == 9 => log.line(&format!("Unfertige VM {} nicht entfernt: {e:#}", u.dir.display())),
                Err(_) => {}
            }
            r.is_err()
        });
        if all.is_empty() {
            return;
        }
    }
}

struct Build<'a> {
    vm: Vm,
    opt: Options,
    rep: &'a Report,
    base: PathBuf,
    own: Unfinished,
    /// Platte in der Sicherung → neue Datei
    files: Vec<(String, PathBuf)>,
}

impl Build<'_> {
    /// Legt eine wachsende Platte an. Mit Blöcken von 1 MiB: Mit den üblichen
    /// 32 MiB bräuchte ein verstreut belegtes Volume viel mehr Platz.
    fn alloc(&mut self, d: &VmDisk, size: i64) -> Result<PathBuf> {
        let base = base_name(&d.path);
        let used = |n: &str| self.files.iter().any(|(_, f)| f.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(n)));
        let name = (1..).map(|i| if i == 1 { format!("{base}.vhdx") } else { format!("{base}_{i}.vhdx") }).find(|n| !used(n));
        let path = self.own.dir.join("Virtual Hard Disks").join(name.unwrap_or_default());
        fs::create_dir_all(path.parent().unwrap_or(&self.own.dir))?;
        ps(&format!("New-VHD -Path {} -SizeBytes {size} -Dynamic -BlockSizeBytes 1MB | Out-Null", at(&path)))
            .with_context(|| format!("Platte {} anlegen", path.display()))?;
        self.files.push((d.path.clone(), path.clone()));
        Ok(path)
    }

    fn create_vm(&mut self) -> Result<()> {
        #[derive(Deserialize)]
        struct Made {
            id: String,
        }
        let (vm, opt) = (&self.vm, &self.opt);
        let memory = if vm.memory_startup < 32 << 20 { RESERVE } else { vm.memory_startup };
        let file = |d: &VmDisk| self.files.iter().find(|(p, _)| *p == d.path).map(|(_, f)| f.display().to_string());
        let disks: Vec<_> = placed(vm)
            .iter()
            .filter_map(|d| {
                let controller = if d.controller.eq_ignore_ascii_case("IDE") { "IDE" } else { "SCSI" };
                Some(json!({"controller": controller, "number": d.controller_number, "location": d.location, "path": file(d)?}))
            })
            .collect();
        ensure!(!disks.is_empty(), "keine Platte wiederhergestellt");
        let nic = |n: &crate::vm::VmNic| json!({"name": n.name, "mac": if opt.keep_mac { &*n.mac } else { "" }, "vlan": n.vlan});
        let spec = json!({
            "name": opt.name, "base": self.base, "generation": vm.generation.max(1), "cpus": vm.cpus.max(1), "memory": memory,
            "dynamic": vm.dynamic_memory && vm.memory_minimum > 0 && vm.memory_maximum >= memory,
            "memory_min": vm.memory_minimum, "memory_max": vm.memory_maximum,
            "secure_boot": vm.secure_boot, "template": vm.secure_boot_template, "tpm": vm.tpm && vm.generation == 2,
            "switch": opt.network, "boot": disks[0]["path"], "disks": disks, "nics": vm.nics.iter().map(nic).collect::<Vec<_>>(),
        });
        let made: Made = ask(&format!("$s = {} | ConvertFrom-Json\n{CREATE}", quote(&spec.to_string()))).context("VM anlegen")?;
        ensure!(!made.id.is_empty(), "VM-ID fehlt");
        self.own.id = made.id;
        self.own.save()
    }

    fn state(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct State {
            state: String,
        }
        let q = format!(
            "$vm = Get-VM -Id {}\n[pscustomobject]@{{ state = \"$($vm.State)/$($vm.Heartbeat)\" }} | ConvertTo-Json -Compress",
            quote(&self.own.id)
        );
        Ok(ask::<State>(&q)?.state)
    }

    fn rescue_dir(&self) -> PathBuf {
        self.own.dir.join("BastionRescue")
    }
}

fn at(p: &Path) -> String {
    quote(&p.display().to_string())
}

impl target::Build for Build<'_> {
    fn disk(&mut self, d: &VmDisk, size: i64) -> Result<Box<dyn DiskWriter>> {
        #[derive(Deserialize)]
        struct Mounted {
            number: i64,
        }
        let path = self.alloc(d, size)?;
        // Offline: Sonst griffe Windows auf die Partitionen zu, während sie entstehen
        let m: Mounted = ask(&format!(
            "$disk = Mount-VHD -Path {} -NoDriveLetter -Passthru | Get-Disk
if (-not $disk.IsOffline) {{ Set-Disk -Number $disk.Number -IsOffline $true }}
[pscustomobject]@{{ number = $disk.Number }} | ConvertTo-Json -Compress",
            at(&path)
        ))
        .with_context(|| format!("Platte {} einbinden", path.display()))?;
        let device = format!("\\\\.\\PhysicalDrive{}", m.number);
        let end = Instant::now() + Duration::from_secs(5);
        let f = loop {
            match file::open(&device, READ | WRITE, SHARE_KEEP, EXISTING, WRITE_THROUGH) {
                Ok(f) => break f,
                Err(e) if Instant::now() > end => return Err(e).with_context(|| format!("{device} öffnen")),
                Err(_) => sleep(Duration::from_millis(100)),
            }
        };
        say!(self.rep, "Platte {} angelegt ({})", path.display(), human(size));
        Ok(Box::new(Disk { f, path }))
    }

    fn boot_rescue(&mut self, iso: &mut dyn Read, ticket: &[u8]) -> Result<()> {
        let dir = self.rescue_dir();
        private_dir(&dir)?;
        io::copy(iso, &mut File::create_new(dir.join("boot.iso"))?).context("Rettungs-ISO ablegen")?;
        system::write_private(&dir.join("ticket.json"), ticket)?;
        for d in self.vm.disks.clone() {
            self.alloc(&d, d.size)?;
        }
        self.create_vm()?;
        let o = &self.opt;
        ps(&format!(
            "$dir = {}; $vm = Get-VM -Id {}; $sw = {}; $vlan = {}\n{RESCUE}",
            at(&dir),
            quote(&self.own.id),
            quote(&o.recovery_switch),
            o.recovery_vlan
        ))?;
        say!(self.rep, "VM {} startet das Rettungssystem im Netzwerk {}", o.name, o.recovery_switch);
        Ok(())
    }

    fn stopped(&self) -> Result<bool> {
        Ok(self.state()?.starts_with("Off/"))
    }

    fn finish(&mut self) -> Result<String> {
        let o = self.opt.clone();
        if o.recovery_switch.is_empty() {
            self.create_vm()?;
        } else {
            let vlan = if o.network == o.recovery_switch { o.recovery_vlan } else { 0 };
            ps(&format!("$id = {}; $sw = {}; $vlan = {vlan}; $test = ${}\n{AFTER_RESCUE}", quote(&self.own.id), quote(&o.network), o.test))
                .context("Rettungsmedium entfernen")?;
            fs::remove_dir_all(self.rescue_dir())?;
        }
        if !o.cluster.is_empty() {
            ps(&format!("$id = {}; $cluster = {}; $start = ${}\n{REGISTER}", quote(&self.own.id), quote(&o.cluster), o.start))
                .with_context(|| format!("Clusterrolle für {}", o.name))?;
            say!(self.rep, "Clusterrolle {} auf {} registriert", o.name, o.cluster);
        }
        if !o.test {
            self.own.done()?;
        }
        let what = format!("VM {} auf Hyper-V angelegt ({})", o.name, self.own.dir.display());
        if !o.start {
            return Ok(what);
        }
        if o.cluster.is_empty() {
            // Ein Host ohne freien Speicher macht die fertige VM nicht schlecht
            if let Err(e) = ps(&format!("Start-VM -VM (Get-VM -Id {})", quote(&self.own.id))) {
                say!(self.rep, "VM {} bleibt aus: {e:#}", o.name);
                return Ok(what + ", aber nicht gestartet");
            }
        }
        Ok(what + " und gestartet")
    }

    fn abort(&mut self) {
        if let Err(e) = self.own.remove() {
            say!(
                self.rep,
                "{} nicht entfernt, der Agent versucht es nach seinem nächsten Start noch einmal: {e:#}",
                self.own.dir.display()
            );
        }
    }

    fn check_boot(&self, end: Instant, cancel: &Cancel) -> Result<()> {
        ensure!(self.opt.test && !self.own.id.is_empty(), "keine Test-VM");
        say!(self.rep, "Prüfe Netzwerkisolation und Hyper-V-Heartbeat von {}", self.own.id);
        ps(&format!(
            "$vm = Get-VM -Id {}
if ($vm.Name -ne {} -or @(Get-VMNetworkAdapter -VM $vm).Count -ne 0) {{ throw 'Test-VM oder Netzwerkisolation nicht bestätigt' }}
Set-VM -VM $vm -AutomaticStartAction Nothing
Start-VM -VM $vm",
            quote(&self.own.id),
            quote(&self.opt.name)
        ))?;
        loop {
            cancel.sleep(Duration::from_secs(4))?;
            match &*self.state()? {
                "Running/OkApplicationsHealthy" | "Running/OkApplicationsUnknown" => return Ok(()),
                s if s.starts_with("Off/") => bail!("Test-VM wurde vor dem Heartbeat ausgeschaltet"),
                _ => ensure!(Instant::now() < end, "kein Heartbeat vom Gast"),
            }
        }
    }

    fn remove_test(&mut self) -> Result<()> {
        ensure!(self.opt.test && self.opt.name.starts_with("btest-"), "keine Test-VM");
        self.own.remove()
    }
}

struct Disk {
    f: File,
    path: PathBuf,
}

impl DiskWriter for Disk {
    fn write_at(&mut self, b: &[u8], at: u64) -> Result<()> {
        store::write_at(&self.f, b, at).with_context(|| self.path.display().to_string())
    }

    fn zeroed(&self) -> bool {
        true
    }

    fn close(self: Box<Self>) -> Result<()> {
        let Self { f, path } = *self;
        drop(f);
        ps(&format!("Dismount-VHD -Path {}", at(&path))).with_context(|| format!("Platte {} lösen", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Storage, places};
    use super::*;

    #[test]
    fn one_folder_per_drive() {
        let drives = || ["C:", "D:"].map(|n| Storage { name: n.into(), kind: "NTFS".into(), free: 7, ssd: None }).into();
        let names = |default: &str| places(default, drives()).into_iter().map(|d| (d.name, d.free)).collect::<Vec<_>>();
        assert_eq!(names("d:\\VMs\\"), [("d:\\VMs".into(), 7), ("C:\\Hyper-V".into(), 7)]);
        assert_eq!(names(r"\\nas\vm")[0], (r"\\nas\vm".into(), 0));
        assert_eq!(names("").len(), 2);
        let csv = r"C:\ClusterStorage\Volume1\VMs";
        assert_eq!(names(csv), [(csv.into(), 0), (r"C:\Hyper-V".into(), 7), (r"D:\Hyper-V".into(), 7)]);
    }

    #[test]
    fn names() {
        for (p, n) in [("C:\\VMs\\db.vhdx", "db"), ("local-lvm:vm-100-disk-1", "vm-100-disk-1"), ("x/a$b.qcow2", "a_b"), ("...", "disk")] {
            assert_eq!(base_name(p), n);
        }
        for ok in ["SRV01", "Büro 1", "a.b"] {
            assert!(check_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", " x", "x.", "a\\b", "..", "a:b", "CON", "nul.x", "COM1", "a’b"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn first_generation_boots_from_ide() {
        let d = |n: &str, l| VmDisk { path: n.into(), controller: "SCSI".into(), location: l, ..VmDisk::default() };
        let vm = Vm { generation: 1, disks: vec![d("b", 1), d("a", 0), d("c", 2)], ..Vm::default() };
        let got: Vec<_> = placed(&vm).into_iter().map(|d| (d.path, d.controller, d.location)).collect();
        let want = [("a", "IDE", 0), ("b", "SCSI", 0), ("c", "SCSI", 1)].map(|(p, c, l)| (p.to_owned(), c.to_owned(), l));
        assert_eq!(got, want);
        assert_eq!(placed(&Vm { generation: 2, ..vm })[0].controller, "SCSI");
    }
}
