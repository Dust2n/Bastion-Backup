//! Übernimmt Sicherungen anderer Programme: Images als VHDX und Archive von
//! Acronis. Beide werden schreibgeschützt eingebunden und als Systemabbild
//! des Rechners gesichert, von dem sie stammen.

pub mod acronis;

use crate::backup::{self, Params};
use crate::client::Store;
use crate::clock;
use crate::report::{Outcome, Report};
use crate::say;
use crate::system::{self, PARTITION, PsDisk, PsPart, powershell, powershell_json, quote};
use anyhow::{Context, Result, ensure};
use bastion_core::layout::Machine;
use bastion_core::model::{Snapshot, nullable};
use bastion_core::{guid, human};
use bastion_windows::registry;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Job {
    #[serde(deserialize_with = "nullable")]
    files: Vec<String>,
    target_agent: String,
    /// 0: Zeitpunkt, den das Archiv nennt.
    time: i64,
    source: String,
    #[serde(flatten)]
    archive: acronis::Archive,
    /// Leer: die neueste Sicherung.
    backup_id: String,
}

/// Eine eingebundene Sicherung. Verschwindet mit `drop`.
pub struct Imported {
    pub layout: Machine,
    /// Laufwerk auf dem Rechner (`C:`) → wo es hier liegt (`Z:\`).
    pub source: HashMap<String, String>,
    pub system: Origin,
    pub warnings: Vec<String>,
    time: Option<jiff::Timestamp>,
    _mount: Box<dyn std::any::Any>,
}

/// Was die Registrierung im Image über den Rechner sagt.
#[derive(Default)]
pub struct Origin {
    pub hostname: String,
    pub version: String,
    /// So viele Minuten liegt die Ortszeit hinter UTC.
    pub bias: Option<i32>,
    /// Die Uhr im BIOS zeigt UTC.
    pub utc: bool,
    /// Laufwerksbuchstabe → Kennung der Partition
    devices: BTreeMap<char, Vec<u8>>,
}

pub fn run(store: Arc<dyn Store>, rep: &Report, p: Job) -> Result<Outcome> {
    let im = if p.archive.is_set() {
        let which = if p.backup_id.is_empty() { "neuestes Backup".into() } else { format!("Backup {}", p.backup_id) };
        say!(rep, "Öffne das Acronis-Archiv {} über den Acronis-Agent ({which}, schreibgeschützt)", p.archive.path());
        acronis::mount(&p.archive, &p.backup_id)?
    } else {
        say!(rep, "Binde {} schreibgeschützt ein", p.files.iter().map(|f| name_of(f)).collect::<Vec<_>>().join(", "));
        attach(&p.files)?
    };
    if let Some(t) = im.time {
        say!(rep, "Backup vom {}", clock::date(&t.to_string()));
    }
    for w in &im.warnings {
        say!(rep, "Hinweis: {w}");
    }
    let or_dash = |s: &str| if s.is_empty() { "–".to_owned() } else { s.to_owned() };
    say!(rep, "Im Image: {}, {}", or_dash(&im.system.hostname), or_dash(&im.system.version));
    for d in &im.layout.disks {
        say!(
            rep,
            "Datenträger {} ({}): {}, {}, {} Partitionen",
            d.number,
            d.model,
            d.style.to_uppercase(),
            human(d.size),
            d.partitions.len()
        );
    }
    let mut sources = system::sources(&im.layout);
    sources.retain(|s| im.source.contains_key(&s.key));
    for s in &mut sources {
        s.path.clone_from(&im.source[&s.key]);
    }
    ensure!(!sources.is_empty(), "im Image wurde kein lesbares NTFS- oder ReFS-Volume gefunden");
    for s in &sources {
        say!(rep, "Volume {} ({}, {} belegt) eingebunden als {}", s.key, s.label, human(s.used), s.path);
    }
    let when = if p.time > 0 { jiff::Timestamp::from_second(p.time)? } else { im.time.unwrap_or_default() };
    let snap = Snapshot {
        id: backup::new_id()?,
        agent_id: p.target_agent,
        hostname: im.system.hostname.clone(),
        os: "windows".into(),
        kind: "image".into(),
        time: if p.time > 0 || im.time.is_some() { when.to_string() } else { "0001-01-01T00:00:00Z".into() },
        layout: Some(serde_json::to_value(&im.layout)?),
        os_version: im.system.version.clone(),
        imported: p.source,
        warnings: im.warnings.clone(),
        ..Snapshot::default()
    };
    let r = backup::save(store, rep, &Params { kind: "image".into(), ..Params::default() }, snap, &sources, None, Some("import"));
    drop(im);
    rep.log("Images wieder getrennt");
    r
}

fn name_of(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

// ---------- VHDX ----------

struct Images(String);

impl Drop for Images {
    fn drop(&mut self) {
        let _ = powershell(&format!(
            "foreach ($f in @({})) {{ Dismount-DiskImage -ImagePath $f -ErrorAction SilentlyContinue | Out-Null }}",
            self.0
        ));
    }
}

/// Datenträger, die nur zum Lesen da sind, bekommen auf einem Server von
/// selbst keinen Buchstaben.
const ATTACH: &str = r#"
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
      PARTITION
    })
  }
}
ConvertTo-Json -InputObject @($out) -Depth 6 -Compress"#;

pub fn has_windows(letter: &str) -> bool {
    Path::new(&format!("{letter}:\\Windows\\System32\\config\\SYSTEM")).exists()
}

fn attach(files: &[String]) -> Result<Imported> {
    ensure!(!files.is_empty(), "keine Image-Datei angegeben");
    for f in files {
        let kind = Path::new(f).extension().unwrap_or_default().to_ascii_lowercase();
        ensure!(kind == "vhdx" || kind == "vhd", "{f}: nur VHDX- oder VHD-Dateien können importiert werden");
        fs::metadata(f).with_context(|| f.clone())?;
    }
    let list = files.iter().map(|f| quote(f)).collect::<Vec<_>>().join(",");
    let mount = Images(list.clone()); // auch nach einem Fehler wieder trennen
    let script = format!("$files = @({list})\n{}", ATTACH.replace("PARTITION", PARTITION));
    let mut disks: Vec<PsDisk> = powershell_json(&script).context("Image einbinden")?;
    for (i, d) in disks.iter_mut().enumerate() {
        d.number = i as i64; // die erste Datei ist die erste Platte
    }
    let all = disks.iter().flat_map(|d| &d.partitions).map(|p| p.letter.clone());
    let system = all.filter(|l| !l.is_empty()).find(|l| has_windows(l)).unwrap_or_default();
    Ok(Imported { _mount: Box::new(mount), ..foreign(disks, &system, "Image") })
}

/// Beschreibt Platten mit einem Windows, das nicht läuft. `system` ist hier
/// sein Laufwerk.
pub fn foreign(mut disks: Vec<PsDisk>, system: &str, what: &str) -> Imported {
    let (origin, mut warnings) = origin(system, what);
    let (letters, more) = original_letters(&disks, &origin.devices, system);
    warnings.extend(more);
    let mut source = HashMap::new();
    for d in &mut disks {
        for p in &mut d.partitions {
            let here = std::mem::take(&mut p.letter);
            if let Some(l) = letters.get(&here) {
                source.insert(format!("{l}:"), format!("{here}:\\"));
                d.system |= here == system;
                p.letter = l.to_string();
            }
        }
    }
    let windows = letters.get(system).map(|l| format!("{l}:")).unwrap_or_default();
    let mut layout = system::machine(&disks, &windows);
    let uefi = layout.disks.iter().flat_map(|d| &d.partitions).any(|p| p.role == "esp");
    layout.firmware = if uefi { "uefi" } else { "bios" }.into();
    Imported { layout, source, system: origin, warnings, time: None, _mount: Box::new(()) }
}

/// Liest die Registrierung aus `system:\Windows`.
fn origin(system: &str, what: &str) -> (Origin, Vec<String>) {
    if system.is_empty() {
        return (Origin::default(), vec![format!("kein Windows im {what} gefunden: es taugt nur zur Datei-Wiederherstellung")]);
    }
    match read_registry(&format!("{system}:\\Windows\\System32\\config")) {
        Ok(o) => (o, vec![]),
        Err(e) => (Origin::default(), vec![format!("Registry im {what} nicht lesbar: {e:#}")]),
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Liest Kopien: Die Originale sind schreibgeschützt, Windows muss aber noch
/// nachholen, was in ihren Protokollen steht.
fn read_registry(dir: &str) -> Result<Origin> {
    let tmp = Folder(system::state_dir().join("import"));
    let _ = fs::remove_dir_all(&tmp.0);
    system::private_dir(&tmp.0)?;
    for hive in ["SYSTEM", "SOFTWARE"] {
        for ext in ["", ".LOG1", ".LOG2"] {
            let name = format!("{hive}{ext}");
            // Nur den Inhalt: Die Datei selbst kann schreibgeschützt sein
            let r = fs::read(Path::new(dir).join(&name)).and_then(|b| fs::write(tmp.0.join(&name), b));
            if ext.is_empty() {
                r.with_context(|| name)?;
            }
        }
    }
    let mut o = Origin::default();
    {
        let k = registry::load(&tmp.0.join("SYSTEM")).context("SYSTEM")?;
        if let Ok(m) = k.open("MountedDevices") {
            for n in m.names() {
                let letter = n.strip_prefix("\\DosDevices\\").and_then(|l| l.strip_suffix(':')).and_then(|l| l.parse::<char>().ok());
                if let (Some(l), Some(b)) = (letter.filter(char::is_ascii_alphabetic), m.bytes(&n)) {
                    o.devices.insert(l.to_ascii_uppercase(), b);
                }
            }
        }
        let set = k.open("Select").ok().and_then(|s| s.number("Current")).filter(|n| *n > 0).unwrap_or(1);
        let zone = k.open(&format!("ControlSet{set:03}\\Control\\TimeZoneInformation")).ok();
        o.utc = zone.as_ref().and_then(|k| k.number("RealTimeIsUniversal")) == Some(1);
        o.bias = zone.and_then(|k| k.number("ActiveTimeBias")).map(|n| n as u32 as i32);
        let name = k.open(&format!("ControlSet{set:03}\\Control\\ComputerName\\ComputerName")).ok();
        o.hostname = name.and_then(|k| k.text("ComputerName")).unwrap_or_default();
    }
    // Ohne fehlt nur der genaue Name von Windows
    if let Ok(k) = registry::load(&tmp.0.join("SOFTWARE"))
        && let Ok(v) = k.open("Microsoft\\Windows NT\\CurrentVersion")
    {
        o.version = system::version_of(&v);
    }
    Ok(o)
}

// ---------- Laufwerksbuchstaben ----------

/// Woran Windows eine Partition wiedererkennt.
#[derive(Debug, PartialEq)]
enum Device {
    Mbr { signature: u32, offset: i64 },
    Gpt(String),
}

impl Device {
    fn parse(b: &[u8]) -> Option<Self> {
        if let Some(g) = b.strip_prefix(b"DMIO:ID:").filter(|g| g.len() == 16) {
            return Some(Self::Gpt(guid(g, true)));
        }
        let (signature, offset) = b.split_at_checked(4)?;
        Some(Self::Mbr { signature: u32::from_le_bytes(signature.try_into().ok()?), offset: i64::from_le_bytes(offset.try_into().ok()?) })
    }

    fn is(&self, d: &PsDisk, p: &PsPart) -> bool {
        match self {
            Self::Gpt(g) => *g == p.guid.trim_matches(['{', '}', ' ']).to_lowercase(),
            Self::Mbr { signature, offset } => d.signature != 0 && *signature == d.signature && *offset == p.offset,
        }
    }
}

/// Buchstaben, die die Volumes auf ihrem Rechner hatten, nach dem hiesigen.
/// Kennt die Registrierung eines nicht, bekommt es den nächsten freien. Das
/// mit Windows wird dann `C:`.
fn original_letters(disks: &[PsDisk], devices: &BTreeMap<char, Vec<u8>>, system: &str) -> (HashMap<String, char>, Vec<String>) {
    let parts: Vec<_> = disks.iter().flat_map(|d| d.partitions.iter().map(move |p| (d, p))).filter(|(_, p)| !p.letter.is_empty()).collect();
    let mut known: HashMap<String, char> = HashMap::new();
    for (l, b) in devices {
        let Some(dev) = Device::parse(b) else { continue };
        if let Some((_, p)) = parts.iter().find(|(d, p)| dev.is(d, p) && !known.contains_key(&p.letter)) {
            known.insert(p.letter.clone(), *l);
        }
    }
    let mut warnings = vec![];
    // Die Buchstaben von Platten, die hier fehlen, bleiben ihnen
    let mut taken: HashSet<char> = devices.keys().copied().collect();
    if !system.is_empty() && !known.contains_key(system) {
        if known.values().any(|l| *l == 'C') {
            warnings.push("Laufwerksbuchstaben aus dem Image widersprüchlich, neu vergeben (Windows-Volume = C:)".into());
            known.clear();
            taken.clear();
        }
        known.insert(system.into(), 'C');
        taken.insert('C');
    }
    let silent = !warnings.is_empty();
    for (_, p) in parts {
        if known.contains_key(&p.letter) {
            continue;
        }
        let Some(l) = ('D'..='Z').find(|l| !taken.contains(l)) else { break };
        known.insert(p.letter.clone(), l);
        taken.insert(l);
        if !silent {
            warnings.push(format!("Volume {:?} hatte im Image keinen Laufwerksbuchstaben, gesichert als {l}:", p.label));
        }
    }
    (known, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(letter: &str, offset: i64, guid: &str) -> PsPart {
        PsPart { letter: letter.into(), offset, guid: guid.into(), label: letter.into(), ..PsPart::default() }
    }

    fn mbr(signature: u32, offset: i64) -> Vec<u8> {
        [&signature.to_le_bytes()[..], &offset.to_le_bytes()].concat()
    }

    fn letters(disks: &[PsDisk], devices: &[(char, Vec<u8>)], system: &str) -> (Vec<(String, char)>, usize) {
        let (l, w) = original_letters(disks, &devices.iter().cloned().collect(), system);
        let mut l: Vec<_> = l.into_iter().collect();
        l.sort();
        (l, w.len())
    }

    #[test]
    fn drive_letters() {
        let id: Vec<u8> = b"DMIO:ID:".iter().copied().chain((0..16).map(|i| i * 0x11)).collect();
        assert_eq!(Device::parse(&id), Some(Device::Gpt("33221100-5544-7766-8899-aabbccddeeff".into())));
        assert_eq!(Device::parse(&[1, 2, 3]), None);
        let disks = [
            PsDisk { signature: 7, partitions: vec![part("X", 100, ""), part("Y", 200, "")], ..PsDisk::default() },
            PsDisk { partitions: vec![part("Z", 0, "{33221100-5544-7766-8899-AABBCCDDEEFF}")], ..PsDisk::default() },
        ];
        let known = [('C', mbr(7, 100)), ('E', mbr(7, 200)), ('F', id)];
        let own = |a: &[(&str, char)]| a.iter().map(|(a, b)| ((*a).to_owned(), *b)).collect::<Vec<_>>();
        assert_eq!(letters(&disks, &known, "X"), (own(&[("X", 'C'), ("Y", 'E'), ("Z", 'F')]), 0));
        // Unbekannte Volumes, D: gehört einer Platte, die fehlt
        assert_eq!(letters(&disks, &[('D', mbr(9, 1))], "X"), (own(&[("X", 'C'), ("Y", 'E'), ("Z", 'F')]), 2));
        // Ein anderes Volume will C: sein
        assert_eq!(letters(&disks, &[('C', mbr(7, 200))], "X"), (own(&[("X", 'C'), ("Y", 'D'), ("Z", 'E')]), 1));
    }
}
