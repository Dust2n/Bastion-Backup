//! Windows: Platten, Schattenkopien und Dienst.

use super::{Nic, home, run};
use crate::clock;
use crate::hyperv::HyperV;
use crate::target::Hypervisor;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use bastion_core::layout::{Disk, Machine, Partition};
use bastion_core::model::nullable;
use bastion_windows::vss::Shadow;
use bastion_windows::{net, registry, security, service, system as win};
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Attribute von Dateien.
pub mod attribute {
    pub const READ_ONLY: u32 = 0x1;
    pub const DIRECTORY: u32 = 0x10;
    pub const NORMAL: u32 = 0x80;
    pub const SPARSE: u32 = 0x200;
    pub const REPARSE: u32 = 0x400;
    pub const COMPRESSED: u32 = 0x800;
    pub const ENCRYPTED: u32 = 0x4000;
    /// Die sich setzen lassen: schreibgeschützt, versteckt, System, Archiv,
    /// temporär, offline, nicht indiziert.
    pub const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000;
}

/// Pfad ohne Grenze bei 260 Zeichen und ohne Sonderregeln für Namen.
pub fn verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.starts_with("\\\\") { p.into() } else { format!("\\\\?\\{s}").into() }
}

/// Rechte erben neue Dateien hier von ihrem Ordner.
pub fn keep_modes() {}

/// Programme laufen ohne eigenes Fenster.
pub fn quiet(c: &mut Command) -> &mut Command {
    const NO_WINDOW: u32 = 0x0800_0000;
    c.creation_flags(NO_WINDOW)
}

/// Ausgabe eines Programms als Text. Ältere schreiben wie unter DOS.
pub fn output(b: &[u8]) -> Cow<'_, str> {
    std::str::from_utf8(b).map_or_else(|_| win::from_dos(b).into(), Cow::from)
}

pub use win::{hostname, low_priority, uefi};

/// Der wirkliche Pfad, ohne Verknüpfungen.
pub fn canonical(p: &Path) -> io::Result<PathBuf> {
    let c = fs::canonicalize(p)?;
    let s = c.to_string_lossy();
    // `\\?\C:\` versteht nicht jedes Programm
    Ok(s.strip_prefix("\\\\?\\").filter(|r| r.as_bytes().get(1) == Some(&b':')).map_or_else(|| c.clone(), PathBuf::from))
}

/// Legt einen Ordner an, in den nur das System und Administratoren kommen.
/// Unter `C:\ProgramData` kann ihn jeder Benutzer vorher anlegen und behielte
/// als Besitzer die Kontrolle: So einen legt der Agent beiseite.
pub fn private_dir(p: &Path) -> Result<()> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() && security::trusted(p) => return Ok(security::protect(p)?),
        Ok(_) => {
            let aside = format!("{}.fremd-{}", p.display(), clock::now().strftime("%Y%m%d-%H%M%S"));
            fs::rename(p, aside)
                .with_context(|| format!("{} gehört einem anderen Benutzer und lässt sich nicht beiseitelegen", p.display()))?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    security::create_dir(p).with_context(|| p.display().to_string())
}

/// Neue Dateien erben die Rechte ihres Ordners.
pub fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    o
}

pub fn executable(o: &mut OpenOptions) -> &mut OpenOptions {
    o
}

/// Schreibt eine Datei in den Ordner des Agents. Sie ist immer ganz da: Ein
/// Abbruch lässt die alte stehen.
pub fn write_private(p: &Path, b: &[u8]) -> Result<()> {
    if let Some(d) = p.parent().filter(|d| !d.exists() || *d == state_dir()) {
        private_dir(d)?;
    }
    let tmp = p.with_extension("neu");
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp).with_context(|| tmp.display().to_string())?;
    io::Write::write_all(&mut f, b)?;
    f.sync_all()?;
    drop(f);
    Ok(fs::rename(&tmp, p)?)
}

/// Zeigt nicht, was getippt wird, bis `Hidden` wegfällt.
pub struct Hidden {
    _console: bastion_windows::console::Console,
}

impl Hidden {
    pub fn new() -> Result<Self> {
        Ok(Self { _console: bastion_windows::console::Console::hidden()? })
    }
}

pub fn hypervisor() -> Option<Box<dyn Hypervisor>> {
    Some(Box::new(HyperV::here()?))
}

// ---------- PowerShell ----------

fn encoded(script: &str) -> String {
    let all = format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; $ProgressPreference='SilentlyContinue'; $ErrorActionPreference='Stop'
try {{
{script}
}} catch {{
  [Console]::Error.WriteLine($_.Exception.Message)
  exit 1
}}
"
    );
    STANDARD.encode(all.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>())
}

/// Führt ein Skript aus und liefert seine Ausgabe.
pub fn powershell(script: &str) -> Result<String> {
    let args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-InputFormat", "None", "-EncodedCommand"];
    let out = quiet(&mut Command::new("powershell.exe")).args(args).arg(encoded(script)).stdin(Stdio::null()).output()?;
    if out.status.success() {
        return Ok(output(&out.stdout).trim().to_owned());
    }
    let mut e = error_text(&output(&out.stderr));
    if e.is_empty() {
        e = format!("PowerShell: {}", out.status);
    }
    if let Some((i, _)) = e.char_indices().nth(600) {
        e.truncate(i);
        e += " …";
    }
    bail!(e)
}

/// Führt ein Skript aus, das JSON liefert.
pub fn powershell_json<T: serde::de::DeserializeOwned>(script: &str) -> Result<T> {
    let out = powershell(script)?;
    serde_json::from_str(&out)
        .with_context(|| format!("Antwort von PowerShell nicht lesbar: {}", out.chars().take(200).collect::<String>()))
}

/// Text in Hochkommas für PowerShell. Auch typografische beenden dort einen
/// Text.
pub fn quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if ['\'', '‘', '’', '‚', '‛'].contains(&c) {
            out.push(c);
        }
        out.push(c);
    }
    out + "'"
}

/// Fehlermeldung von PowerShell. Umgeleitet schreibt es sie manchmal als XML.
fn error_text(stderr: &str) -> String {
    let mut out = vec![];
    for l in stderr.lines().map(str::trim).filter(|l| !l.is_empty() && *l != "#< CLIXML") {
        if !l.starts_with("<Objs") {
            out.push(l.to_owned());
            continue;
        }
        for part in l.split("<S S=\"Error\">").skip(1).filter_map(|p| p.split("</S>").next()) {
            let pairs =
                [("_x000D_", ""), ("_x000A_", " "), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&apos;", "'"), ("&amp;", "&")];
            let t = pairs.iter().fold(part.to_owned(), |s, (a, b)| s.replace(a, b)).trim().to_owned();
            if !t.is_empty() {
                out.push(t);
            }
        }
    }
    out.join(" · ")
}

// ---------- Platten ----------

/// Partition, wie sie das Speichermodul von Windows nennt.
#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "PascalCase")]
pub struct PsPart {
    pub number: i64,
    pub offset: i64,
    pub size: i64,
    pub gpt_type: String,
    pub mbr_type: i64,
    pub active: bool,
    pub letter: String,
    #[serde(rename = "FS")]
    pub fs: String,
    pub label: String,
    pub free: i64,
    #[serde(rename = "VSize")]
    pub vsize: i64,
    /// Kennung der Partition (GPT), nur bei eingebundenen Platten.
    pub guid: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "PascalCase")]
pub struct PsDisk {
    pub number: i64,
    pub size: i64,
    pub style: String,
    pub model: String,
    pub serial: String,
    pub system: bool,
    /// Kennung der Platte (MBR), nur bei eingebundenen Platten.
    pub signature: u32,
    #[serde(deserialize_with = "nullable")]
    pub partitions: Vec<PsPart>,
}

/// Eine Partition als Objekt. `$_` ist die Partition, `$v` ihr Volume.
pub const PARTITION: &str = r#"[pscustomobject]@{
        Number = $_.PartitionNumber; Offset = $_.Offset; Size = $_.Size; GptType = "$($_.GptType)"; Guid = "$($_.Guid)";
        MbrType = [int]$_.MbrType; Active = [bool]$_.IsActive; Letter = "$($_.DriveLetter)".Trim([char]0).Trim();
        FS = "$($v.FileSystem)"; Label = "$($v.FileSystemLabel)"; Free = [int64]$v.SizeRemaining; VSize = [int64]$v.Size
      }"#;

pub fn layout() -> Result<Machine> {
    let script = format!(
        r#"$disks = @(Get-Disk | Where-Object {{ $null -ne $_.Number -and $_.BusType -ne 'USB' -and $_.OperationalStatus -eq 'Online' }} | ForEach-Object {{
  $d = $_
  [pscustomobject]@{{
    Number = $d.Number; Size = $d.Size; Style = "$($d.PartitionStyle)"; Model = "$($d.FriendlyName)";
    Serial = "$($d.SerialNumber)".Trim(); System = ($d.IsSystem -or $d.IsBoot);
    Partitions = @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue | ForEach-Object {{
      $v = $null; try {{ $v = $_ | Get-Volume -ErrorAction Stop }} catch {{}}
      {PARTITION}
    }})
  }}
}})
ConvertTo-Json -InputObject $disks -Depth 6 -Compress"#
    );
    let disks: Vec<PsDisk> = powershell_json(&script).context("Datenträger-Layout")?;
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
    Ok(Machine { firmware: if uefi() { "uefi" } else { "bios" }.into(), ..machine(&disks, &system) })
}

pub const ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const MSR: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
const RECOVERY: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";

/// `system` ist das Laufwerk mit Windows.
pub fn machine(disks: &[PsDisk], system: &str) -> Machine {
    let partition = |d: &PsDisk, p: &PsPart| {
        let gpt = p.gpt_type.trim_matches(['{', '}']).to_lowercase();
        let mount = if p.letter.is_empty() { String::new() } else { format!("{}:", p.letter.to_uppercase()) };
        let mbr = !d.style.eq_ignore_ascii_case("gpt");
        let fs = p.fs.to_lowercase();
        let role = match (&*gpt, p.mbr_type) {
            (ESP, _) | (_, 0xef) => "esp",
            (MSR, _) => "msr",
            (RECOVERY, _) | (_, 0x27) => "recovery",
            _ if mount.is_empty() && d.style.eq_ignore_ascii_case("mbr") && p.active => "boot", // „System-reserviert“
            _ if mount.is_empty() => "other",
            _ if mount == system => "system",
            _ => "data",
        };
        let saved = ["system", "data"].contains(&role) && ["ntfs", "refs"].contains(&&*fs);
        Partition {
            number: p.number,
            offset: p.offset,
            size: p.size,
            typ: if mbr { format!("0x{:02x}", p.mbr_type) } else { gpt.clone() },
            role: role.into(),
            fs,
            label: p.label.clone(),
            used: if p.vsize > 0 { p.vsize - p.free } else { 0 },
            active: p.active,
            volume: if saved { mount.clone() } else { String::new() },
            mount,
            ..Partition::default()
        }
    };
    let disk = |d: &PsDisk| Disk {
        number: d.number,
        path: format!("\\\\.\\PhysicalDrive{}", d.number),
        size: d.size,
        style: d.style.to_lowercase(),
        model: d.model.clone(),
        serial: d.serial.clone(),
        system: d.system,
        partitions: d.partitions.iter().map(|p| partition(d, p)).collect(),
    };
    Machine { os: "windows".into(), disks: disks.iter().map(disk).collect(), ..Machine::default() }
}

/// Eingefrorener Stand eines Volumes. Verschwindet mit `drop`.
pub struct Snap {
    pub root: PathBuf,
    pub kind: &'static str,
    /// Was dazu ins Protokoll gehört.
    pub info: &'static str,
    pub warning: Option<String>,
    _shadow: Option<Shadow>,
    /// Kennung einer Kopie ohne Writer.
    plain: String,
}

impl Drop for Snap {
    fn drop(&mut self) {
        if !self.plain.is_empty() {
            let q = quote(&format!("ID='{}'", self.plain));
            let _ = powershell(&format!("Get-CimInstance Win32_ShadowCopy -Filter {q} | Remove-CimInstance"));
        }
    }
}

impl Snap {
    /// `volume` ist ein Laufwerk (`C:`).
    pub fn create(volume: &str) -> Result<Self> {
        let volume = format!("{}\\", volume.trim_end_matches('\\'));
        let e = match Shadow::create(&volume) {
            Ok(s) => {
                let mut root = s.device.clone();
                if root.is_empty() {
                    // Manche Systeme nennen das Gerät nur WMI
                    let q = quote(&format!("ID='{}'", s.id));
                    root = powershell(&format!("(Get-CimInstance Win32_ShadowCopy -Filter {q}).DeviceObject"))?;
                }
                ensure!(!root.is_empty(), "Gerätepfad der Schattenkopie {} nicht ermittelbar", s.id);
                let (info, warning) = if s.failed.is_empty() {
                    ("VSS-Snapshot mit Writern (anwendungskonsistent)", None)
                } else {
                    let list = s.failed.join("; ");
                    let w = format!("Nicht alle Dienste haben ihre Daten festgeschrieben, deren Daten sind nur absturzkonsistent: {list}");
                    ("VSS-Snapshot mit Writern", Some(w))
                };
                let root = format!("{}\\", root.trim_end_matches('\\')).into();
                return Ok(Self { root, kind: "vss", info, warning, _shadow: Some(s), plain: String::new() });
            }
            Err(e) => e,
        };
        #[derive(Deserialize)]
        struct Made {
            id: String,
            device: String,
        }
        let made: Made = powershell_json(&format!(
            r#"$r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{{Volume={}; Context='ClientAccessible'}}
if ($r.ReturnValue -ne 0) {{ throw "VSS-Fehler $($r.ReturnValue)" }}
$s = Get-CimInstance Win32_ShadowCopy -Filter "ID='$($r.ShadowID)'"
[pscustomobject]@{{ id = "$($r.ShadowID)"; device = "$($s.DeviceObject)" }} | ConvertTo-Json -Compress"#,
            quote(&volume)
        ))
        .with_context(|| format!("VSS-Snapshot von {volume} fehlgeschlagen: {e}; ohne Writer"))?;
        Ok(Self {
            root: format!("{}\\", made.device).into(),
            kind: "vss",
            info: "",
            warning: Some(format!("VSS-Writer nicht nutzbar ({e}) – Snapshot ohne Writer, Datenbanken nur absturzkonsistent")),
            _shadow: None,
            plain: made.id,
        })
    }
}

/// Laufwerk, in dem `p` liegt, und der Weg darunter.
pub fn volume_of(p: &str) -> (String, String) {
    let at = if p.as_bytes().get(1) == Some(&b':') { 2 } else { 0 };
    (p[..at].into(), p[at..].trim_start_matches(['\\', '/']).replace('/', "\\"))
}

/// Formatiert ein Datenlaufwerk neu.
pub fn format_volume(key: &str, fs_type: &str, label: &str) -> Result<()> {
    let letter = key.trim_end_matches(':').to_uppercase();
    ensure!(letter.len() == 1 && letter.as_bytes()[0].is_ascii_uppercase(), "Volume {key} kann nicht formatiert werden");
    let system = std::env::var("SystemDrive").unwrap_or_default();
    ensure!(
        !key.eq_ignore_ascii_case(&system),
        "das System-Volume {key} kann nicht im laufenden Betrieb formatiert werden (Image-Wiederherstellung verwenden)"
    );
    let fs_type = if fs_type.is_empty() { "NTFS".into() } else { fs_type.to_uppercase() };
    let (fs_type, label) = (quote(&fs_type), quote(label));
    powershell(&format!(
        "Format-Volume -DriveLetter {letter} -FileSystem {fs_type} -NewFileSystemLabel {label} -Force -Confirm:$false | Out-Null"
    ))
    .map(drop)
}

pub fn reboot(delay: i64, msg: &str) -> Result<()> {
    run("shutdown.exe", &["/r", "/f", "/t", &delay.max(0).to_string(), "/c", msg, "/d", "p:4:1"]).map(drop)
}

/// Name aus einer Registrierung: `Windows 11 Pro 23H2 (22631)`.
pub fn version_of(k: &registry::Key) -> String {
    let text = |n| k.text(n).unwrap_or_default();
    let (mut name, build) = (text("ProductName"), text("CurrentBuild"));
    if build.parse::<u32>().is_ok_and(|n| n >= 22000) {
        name = name.replacen("Windows 10", "Windows 11", 1); // so nennt es Windows selbst nicht
    }
    format!("{name} {} ({build})", text("DisplayVersion")).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn os_version() -> String {
    registry::machine("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion").map_or_else(|_| "Windows".into(), |k| version_of(&k))
}

fn mac(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

pub fn nics() -> Vec<Nic> {
    let usable = |ip: &std::net::IpAddr| match ip {
        std::net::IpAddr::V4(ip) => !ip.is_link_local(),
        std::net::IpAddr::V6(ip) => !ip.is_unicast_link_local(),
    };
    let one = |a: net::Adapter| Nic { name: a.name, mac: mac(&a.mac), ips: a.ips.into_iter().filter(|(ip, _)| usable(ip)).collect() };
    net::adapters().unwrap_or_default().into_iter().map(one).collect()
}

/// Einstellungen des Netzes für das Rettungssystem.
pub fn network() -> Vec<Value> {
    let v4 = |l: &[std::net::IpAddr]| l.iter().filter(|ip| ip.is_ipv4()).map(ToString::to_string).collect::<Vec<_>>();
    let one = |a: net::Adapter| {
        let (gateway, dns) = (v4(&a.gateways).into_iter().next().unwrap_or_default(), v4(&a.dns));
        let nic = Nic { ips: a.ips, ..Nic::default() };
        let ips: Vec<_> = nic.v4().into_iter().filter(|ip| !ip.starts_with("169.254.")).collect();
        (!ips.is_empty()).then(|| json!({"mac": mac(&a.mac), "dhcp": a.dhcp, "ips": ips, "gateway": gateway, "dns": dns}))
    };
    net::adapters().unwrap_or_default().into_iter().filter_map(one).collect()
}

// ---------- Dienst ----------

pub const PROGRAM: &str = "bastion-agent.exe";
const SERVICE: &str = "BastionAgent";
const TITLE: &str = "Bastion Backup Agent";
const ABOUT: &str = "Sichert diesen Computer auf den zentralen Bastion-Server.";

fn known_dir(var: &str, other: &str) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map_or_else(|| other.into(), PathBuf::from)
}

pub fn install_dir() -> PathBuf {
    known_dir("ProgramFiles", "C:\\Program Files").join("Bastion")
}

pub fn state_dir() -> PathBuf {
    home().unwrap_or_else(|| known_dir("ProgramData", "C:\\ProgramData").join("Bastion"))
}

pub fn config_path() -> PathBuf {
    state_dir().join("agent.json")
}

/// Führt den Agent als Dienst aus, von Hand gestartet im Vordergrund.
pub fn run_service(serve: fn() -> Result<()>, stop: fn()) -> Result<()> {
    let work = move || {
        if let Ok(me) = std::env::current_exe() {
            register(&me); // Version nach einem Update
        }
        // Windows braucht dafür mitunter Sekunden, die Aufträge warten nicht
        std::thread::spawn(restart_task);
        if serve().is_err() {
            std::process::exit(1); // Windows startet ihn neu
        }
    };
    if service::run(SERVICE, work, stop)? { Ok(()) } else { serve() }
}

pub fn install_service(program: &Path) -> Result<()> {
    register(program);
    service::install(SERVICE, TITLE, ABOUT, &format!("\"{}\" run", program.display()))?;
    restart_task();
    Ok(())
}

const RESTART_TASK: &str = "Bastion-Agent nachstarten";

/// Reißt der Dienst beim Hochfahren das Startlimit von Windows, versucht es
/// Windows nicht noch einmal. Das übernimmt eine Aufgabe: zwei Minuten nach
/// jedem gescheiterten Start und zehn Minuten nach dem Hochfahren. Einen von
/// Hand angehaltenen Dienst lässt sie in Ruhe.
fn restart_task() {
    let failed = format!(
        "<QueryList><Query Id='0' Path='System'><Select Path='System'>*[System[Provider[@Name='Service Control Manager'] and \
         (EventID=7000 or EventID=7009)] and EventData[Data='{TITLE}']]</Select></Query></QueryList>"
    );
    let xml = format!(
        "<Task version='1.2' xmlns='http://schemas.microsoft.com/windows/2004/02/mit/task'>\
         <RegistrationInfo><Description>Startet den Dienst {SERVICE}, wenn Windows damit gescheitert ist.</Description></RegistrationInfo>\
         <Triggers><BootTrigger><Delay>PT10M</Delay></BootTrigger>\
         <EventTrigger><Subscription>{}</Subscription><Delay>PT2M</Delay></EventTrigger></Triggers>\
         <Principals><Principal id='a'><UserId>S-1-5-18</UserId><RunLevel>HighestAvailable</RunLevel></Principal></Principals>\
         <Settings><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\
         <ExecutionTimeLimit>PT5M</ExecutionTimeLimit></Settings>\
         <Actions Context='a'><Exec><Command>%SystemRoot%\\System32\\sc.exe</Command><Arguments>start {SERVICE}</Arguments></Exec></Actions></Task>",
        failed.replace('<', "&lt;").replace('>', "&gt;")
    );
    let file = state_dir().join("nachstart.xml");
    let utf16: Vec<u8> = std::iter::once(0xfeff).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    if write_private(&file, &utf16).is_ok() {
        let _ = run("schtasks.exe", &["/Create", "/F", "/TN", RESTART_TASK, "/XML", &file.display().to_string()]);
        let _ = fs::remove_file(&file);
    }
}

pub fn stop_service() {
    let _ = service::stop(SERVICE);
}

const PROGRAMS: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\BastionAgent";

/// Trägt den Agent unter „Installierte Apps“ ein.
fn register(exe: &Path) {
    let write = || -> io::Result<()> {
        let k = registry::create_machine(PROGRAMS)?;
        let (path, dir) = (exe.display().to_string(), exe.parent().unwrap_or(exe).display().to_string());
        let remove = format!("\"{path}\" uninstall");
        let server = crate::config::Config::load().map(|c| c.server).unwrap_or_default();
        for (name, v) in [
            ("DisplayName", TITLE),
            ("DisplayVersion", crate::VERSION),
            ("Publisher", "Bastion Backup"),
            ("InstallLocation", &dir),
            ("DisplayIcon", &path),
            ("UninstallString", &remove),
            ("QuietUninstallString", &remove),
            ("Comments", ABOUT),
            ("URLInfoAbout", &server),
            ("HelpLink", &server),
        ] {
            k.set_text(name, v)?;
        }
        if k.text("InstallDate").unwrap_or_default().is_empty() {
            k.set_text("InstallDate", &clock::now().strftime("%Y%m%d").to_string())?;
        }
        k.set_number("EstimatedSize", (fs::metadata(exe)?.len() >> 10) as u32)?;
        k.set_number("NoModify", 1)?;
        k.set_number("NoRepair", 1)
    };
    let _ = write();
}

/// Startet einen Befehl, der dieses Programm überlebt.
fn detached(script: &str) -> io::Result<()> {
    const DETACHED: u32 = 0x8;
    const NEW_GROUP: u32 = 0x200;
    Command::new("cmd.exe").raw_arg(format!("/c {script}")).creation_flags(DETACHED | NEW_GROUP).spawn().map(drop)
}

/// Entfernt Dienst, Programm und Einstellungen. Das laufende Programm kann
/// sich nicht selbst löschen, das übernimmt danach ein Befehl.
pub fn uninstall() {
    let _ = registry::delete_machine(PROGRAMS);
    let _ = run("schtasks.exe", &["/Delete", "/F", "/TN", RESTART_TASK]);
    let (program, state) = (install_dir(), state_dir());
    let wait = "ping -n 4 127.0.0.1 >nul";
    let _ = service::remove(SERVICE); // verschwindet, sobald er steht
    let _ = detached(&format!(
        "{wait} & sc.exe stop {SERVICE} & {wait} & {wait} & rmdir /s /q \"{}\" & rmdir /s /q \"{}\"",
        program.display(),
        state.display()
    ));
}

// ---------- Image im laufenden System zurückspielen ----------

/// Rettungssystem (WinPE) auf der Platte. Der Eintrag im Startmenü gilt nur
/// für den nächsten Start.
fn stage_dir() -> PathBuf {
    format!("{}\\BastionRecovery", known_dir("SystemDrive", "C:").display()).into()
}

#[derive(serde::Serialize, Deserialize, Default)]
#[serde(default)]
struct Entry {
    loader: String,
    ramdisk: String,
    job_id: i64,
}

fn bcdedit(args: &[&str]) -> Result<String> {
    run("bcdedit.exe", args)
}

/// Legt einen Eintrag an und liefert seine Kennung.
fn bcd_create(args: &[&str]) -> Result<String> {
    let out = bcdedit(&[&["/create", "/d", "Bastion Restore"], args].concat())?;
    let id = out.find('{').and_then(|a| Some(&out[a..=a + out[a..].find('}')?]));
    Ok(id.filter(|i| i.len() == 38).with_context(|| format!("bcdedit: keine Kennung in {out:?}"))?.into())
}

/// Jeder Benutzer kann unter `C:\` Ordner anlegen. Deshalb zählt nur einer,
/// den der Agent angelegt hat.
fn staged() -> Option<Entry> {
    let dir = stage_dir();
    let b = Some(&dir).filter(|d| security::is_protected(d)).and_then(|d| fs::read(d.join("bcd.json")).ok())?;
    serde_json::from_slice(&b).ok()
}

pub fn unstage() {
    if let Some(e) = staged() {
        if !e.loader.is_empty() {
            let _ = bcdedit(&["/delete", &e.loader, "/cleanup"]);
        }
        if !e.ramdisk.is_empty() {
            let _ = bcdedit(&["/delete", &e.ramdisk]);
        }
    }
    let _ = fs::remove_dir_all(stage_dir());
}

/// Auftrag, für den das Rettungssystem bereitlag.
pub fn staged_job() -> Option<i64> {
    let e = staged()?;
    unstage();
    Some(e.job_id).filter(|j| *j != 0)
}

pub fn stage(job: i64, ticket: &Value, fetch: &dyn Fn(&str, &Path) -> Result<()>) -> Result<()> {
    unstage();
    let dir = stage_dir();
    let r = (|| {
        security::create_dir(&dir).with_context(|| dir.display().to_string())?;
        fetch("rescue/winpe.wim", &dir.join("boot.wim"))
            .context("Rettungssystem nicht verfügbar (auf dem Server mit rescue/winpe/build.ps1 erstellen)")?;
        let windows = known_dir("SystemRoot", "C:\\Windows");
        let sdi = ["Boot\\DVD\\EFI\\boot.sdi", "Boot\\DVD\\PCAT\\boot.sdi"].iter().map(|p| windows.join(p)).find(|p| p.exists());
        fs::copy(sdi.context("boot.sdi nicht gefunden")?, dir.join("boot.sdi"))?;
        // Ohne die eigenen Treiber nutzt WinPE die, die es mitbringt
        let _ = powershell(&drivers(&dir));
        write_private(&dir.join("ticket.json"), &serde_json::to_vec_pretty(ticket)?)?;
        boot_entry(&dir, job)
    })();
    if r.is_err() {
        unstage();
    }
    r
}

fn boot_entry(dir: &Path, job: i64) -> Result<()> {
    let full = dir.display().to_string();
    let (drive, rel) = full.split_at(2);
    let mut e = Entry { job_id: job, ..Entry::default() };
    // Was schon angelegt ist, findet `unstage` hier wieder
    let note = |e: &Entry| write_private(&dir.join("bcd.json"), &serde_json::to_vec(e)?);
    e.ramdisk = bcd_create(&["/device"])?;
    note(&e)?;
    bcdedit(&["/set", &e.ramdisk, "ramdisksdidevice", &format!("partition={drive}")])?;
    bcdedit(&["/set", &e.ramdisk, "ramdisksdipath", &format!("{rel}\\boot.sdi")])?;
    e.loader = bcd_create(&["/application", "osloader"])?;
    note(&e)?;
    let device = format!("ramdisk=[{drive}]{rel}\\boot.wim,{}", e.ramdisk);
    let load = format!("\\windows\\system32\\boot\\winload.{}", if uefi() { "efi" } else { "exe" });
    for (name, v) in
        [("device", &*device), ("osdevice", &device), ("path", &load), ("systemroot", "\\windows"), ("winpe", "yes"), ("detecthal", "yes")]
    {
        bcdedit(&["/set", &e.loader, name, v])?;
    }
    bcdedit(&["/bootsequence", &e.loader]).map(drop)
}

/// Gibt WinPE die Treiber dieses Rechners für Netzwerk und Platten mit.
fn drivers(dir: &Path) -> String {
    format!(
        r#"$dir = {}
$drv = Join-Path $dir 'drivers'; $mnt = Join-Path $dir 'mount'
New-Item -ItemType Directory -Force $drv, $mnt | Out-Null
$infs = Get-CimInstance Win32_PnPSignedDriver | Where-Object {{ $_.DeviceClass -in 'NET','SCSIADAPTER','HDC' -and $_.InfName -like 'oem*.inf' }} | Select-Object -ExpandProperty InfName -Unique
foreach ($i in $infs) {{ pnputil.exe /export-driver $i $drv | Out-Null }}
if (@(Get-ChildItem $drv -Recurse -Filter *.inf).Count -gt 0) {{
  dism.exe /Mount-Image /ImageFile:"$dir\boot.wim" /Index:1 /MountDir:"$mnt" /Quiet | Out-Null
  if ($LASTEXITCODE -ne 0) {{ throw "DISM: $LASTEXITCODE" }}
  dism.exe /Image:"$mnt" /Add-Driver /Driver:"$drv" /Recurse /ForceUnsigned /Quiet | Out-Null
  dism.exe /Unmount-Image /MountDir:"$mnt" /Commit /Quiet | Out-Null
}}
Remove-Item -Recurse -Force $drv, $mnt -ErrorAction SilentlyContinue"#,
        quote(&dir.display().to_string())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(quote("Kim's ’x"), "'Kim''s ’’x'");
        assert_eq!(error_text("#< CLIXML\r\n<Objs><S S=\"Error\">geht &lt;nicht&gt;_x000D__x000A_</S></Objs>"), "geht <nicht>");
        assert_eq!(volume_of("C:\\Daten\\x"), ("C:".into(), "Daten\\x".into()));
        assert_eq!(verbatim(Path::new("C:\\x")), Path::new("\\\\?\\C:\\x"));
    }
}
