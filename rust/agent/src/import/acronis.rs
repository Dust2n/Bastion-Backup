//! Liest Archive von Acronis (`.tibx`, `.tib`) über den Acronis-Agent auf
//! diesem Rechner. Ihr Format ist nicht offengelegt.

use super::{Imported, has_windows, name_of, origin};
use crate::foreign::{self, ESP, PsDisk, PsPart};
use crate::report::{Outcome, Report};
use crate::say;
use crate::system::{self, quiet};
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_windows::net::{self, Letter};
use bastion_windows::{file, service, system as win};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const MIB: i64 = 1 << 20;
const SERVICE: &str = "MMS";

/// Ort mit Archiven oder ein Archiv, mit den Zugangsdaten dafür.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Archive {
    /// `\\server\freigabe\ordner\PC1.tibx`
    #[serde(alias = "path")]
    archive: String,
    share_user: String,
    share_password: String,
    archive_password: String,
}

impl Archive {
    pub fn is_set(&self) -> bool {
        !self.archive.is_empty()
    }

    pub fn path(&self) -> &str {
        &self.archive
    }

    fn login(&self) -> Option<String> {
        (!self.share_user.is_empty()).then(|| format!("--credentials={},{}", self.share_user, self.share_password))
    }

    /// Angaben zum Archiv für `acrocmd`. Zugangsdaten stehen gleich hinter
    /// dem, wofür sie gelten.
    fn args(&self, path: &str) -> Result<Vec<String>> {
        let parts = path.trim().rsplit_once(['\\', '/']).filter(|(dir, name)| !dir.is_empty() && !name.is_empty());
        let (dir, name) =
            parts.with_context(|| format!("{path}: vollständigen Pfad zur Archivdatei angeben (z. B. \\\\server\\freigabe\\PC1.tibx)"))?;
        self.check()?;
        let password = (!self.archive_password.is_empty()).then(|| format!("--password={}", self.archive_password));
        Ok([Some(format!("--loc={dir}")), self.login(), Some(format!("--arc={name}")), password].into_iter().flatten().collect())
    }

    fn check(&self) -> Result<()> {
        let comma = [&self.share_user, &self.share_password, &self.archive_password].iter().any(|s| s.contains(','));
        ensure!(!comma, "Benutzername und Passwörter dürfen für acrocmd kein Komma enthalten");
        Ok(())
    }
}

/// Was unter einem Ort liegt.
#[derive(Serialize, Default)]
struct Catalog {
    path: String,
    scanned: i64,
    folders: usize,
    archives: Vec<ArchiveInfo>,
    /// Ordner, die sich nicht lesen ließen.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<String>,
}

#[derive(Serialize, Default)]
struct ArchiveInfo {
    path: String,
    /// Ordner unter dem Ort.
    folder: String,
    name: String,
    size: i64,
    modified: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    kind: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    backups: Vec<Backup>,
    /// Volumes der neuesten Sicherung.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    volumes: Vec<VolumeInfo>,
    #[serde(skip_serializing_if = "String::is_empty")]
    error: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
struct Backup {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    time: i64,
    size: i64,
}

#[derive(Serialize)]
struct VolumeInfo {
    letter: String,
    label: String,
    fs: String,
    size: i64,
}

#[derive(Default, Debug, PartialEq)]
struct Part {
    /// Platte und Nummer: `1-3`
    key: String,
    number: i64,
    label: String,
    letter: String,
    flags: String,
    size: i64,
    fs: String,
    guid: String,
}

impl Part {
    fn readable(&self) -> bool {
        self.fs == "ntfs" || self.fs == "refs"
    }
}

#[derive(Default, Debug)]
struct Disk {
    size: i64,
    gpt: bool,
    parts: Vec<Part>,
}

// ---------- acrocmd ----------

struct Tool(PathBuf);

/// Über ihn liest `acrocmd` jedes Archiv. Ohne ihn nennt es nur einen
/// Verbindungsfehler.
fn service_up(name: &str) -> Result<()> {
    // Kennt Windows den Dienst nicht, meldet sich `acrocmd` selbst
    ensure!(
        service::running(name).unwrap_or(true),
        "Der Dienst „Acronis Managed Machine Service“ ({name}) läuft auf {} nicht. Bitte dort in der Windows-Diensteverwaltung (services.msc) starten und den Vorgang wiederholen",
        win::hostname()
    );
    Ok(())
}

/// Interne Angaben, die niemandem helfen.
fn noise(l: &str) -> bool {
    const START: [&str; 10] = ["$module", "CommandID", "Tol::", "Fehler:", "Error:", "code =", "FailCount", "`anonymous", "Total time", ""];
    START.iter().any(|s| if s.is_empty() { l.is_empty() } else { l.starts_with(s) })
        || l.contains(".cpp(")
        || l.contains(": c:\\b\\")
        || l.contains("error occurred while executing")
}

impl Tool {
    fn find() -> Result<Self> {
        let dirs = [std::env::var("ProgramFiles").unwrap_or_default(), "C:\\Program Files".into()];
        let all = dirs.iter().map(|d| Path::new(d).join("Acronis\\CommandLineTool\\acrocmd.exe"));
        let tool = Self(all.into_iter().find(|p| p.is_absolute() && p.exists()).context(
            "auf diesem Rechner ist kein Acronis-Agent mit Kommandozeilenwerkzeug (acrocmd.exe) installiert: für den Import von .tibx-Archiven einen Rechner mit Acronis Cyber Protect und Bastion-Agent wählen",
        )?);
        service_up(SERVICE)?;
        Ok(tool)
    }

    fn run(&self, what: &[&str], args: &[String]) -> Result<String> {
        let mut child = quiet(&mut Command::new(&self.0))
            .args(what)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("acrocmd")?;
        let id = child.id();
        // Ein großes Archiv auf einer langsamen Freigabe dauert, aber nicht ewig
        let end = Instant::now() + Duration::from_secs(15 * 60);
        let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
        let read = |r: Option<&mut dyn std::io::Read>| {
            let mut b = vec![];
            r.map(|r| r.read_to_end(&mut b));
            system::output(&b).replace('\r', "")
        };
        let (text, more, status) = std::thread::scope(|s| {
            let a = s.spawn(|| read(out.as_mut().map(|r| r as _)));
            let b = s.spawn(|| read(err.as_mut().map(|r| r as _)));
            let status = loop {
                match child.try_wait() {
                    Ok(Some(s)) => break Some(s),
                    Ok(None) if Instant::now() < end => sleep(Duration::from_millis(50)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                }
            };
            (a.join().unwrap_or_default(), b.join().unwrap_or_default(), status)
        });
        let status = status.ok_or_else(|| anyhow!("acrocmd {} antwortet nicht (Prozess {id} beendet)", what.join(" ")))?;
        if status.success() {
            return Ok(text);
        }
        // Er kann auch mitten im Vorgang ausfallen
        service_up(SERVICE)?;
        let lines: Vec<_> = text.lines().chain(more.lines()).map(str::trim).filter(|l| !noise(l)).take(4).collect();
        let why = if lines.is_empty() { status.to_string() } else { lines.join(" · ") };
        bail!("acrocmd {}: {why}", what.join(" "))
    }

    fn backups(&self, archive: &[String]) -> Result<Vec<Backup>> {
        Ok(parse_backups(&self.run(&["list", "backups"], &[archive, &["--output=raw".into()]].concat())?))
    }

    fn content(&self, backup: &[String]) -> Result<Vec<Disk>> {
        parse_content(&self.run(&["list", "content"], &[backup, &["--output=raw".into()]].concat())?)
    }
}

// ---------- Ausgaben lesen ----------

fn is_guid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// `<Name>\t<Art>\t<Änderung>`
fn parse_archives(out: &str) -> Vec<(String, String)> {
    let one = |l: &str| {
        let (name, rest) = l.split_once('\t').filter(|(n, _)| !n.trim().is_empty() && !n.starts_with(' '))?;
        Some((name.trim().to_owned(), rest.split('\t').next().unwrap_or(rest).trim().to_owned()))
    };
    out.lines().filter_map(one).collect()
}

/// `<Kennung>\t<Art>\t<Merkmal>\t<Zeit>\t<Größe>`
fn parse_backups(out: &str) -> Vec<Backup> {
    let one = |l: &str| {
        let f: Vec<_> = l.split('\t').map(str::trim).collect();
        let time = f.get(3).filter(|_| is_guid(f[0]))?;
        Some(Backup { id: f[0].into(), kind: f[1].into(), time: parse_time(time), size: f.get(4).map_or(0, |s| parse_size(s)) })
    };
    out.lines().filter_map(one).collect()
}

/// 0: nicht lesbar
fn parse_time(s: &str) -> i64 {
    let formats = ["%d.%m.%Y %H:%M:%S", "%m/%d/%Y %I:%M:%S %p", "%Y-%m-%d %H:%M:%S", "%m/%d/%Y %H:%M:%S", "%d/%m/%Y %H:%M:%S"];
    let t = formats.iter().find_map(|f| DateTime::strptime(f, s).ok());
    t.and_then(|t| t.to_zoned_datetime(TimeZone::system()).ok()).map_or(0, |z| z.timestamp().as_second())
}

/// Ohne lesbare Zeit ist es die letzte in der Liste.
fn newest(list: &[Backup]) -> Result<&Backup> {
    let last = list.last().context("das Archiv enthält kein Backup")?;
    Ok(list.iter().filter(|b| b.time > last.time).max_by_key(|b| b.time).unwrap_or(last))
}

/// `80 GB`, `78,85 GB`, `1.024,5 MB` oder `19.588.874.240 Bytes`
fn parse_size(s: &str) -> i64 {
    let mut f = s.split_whitespace();
    let (num, unit) = (f.next().unwrap_or_default(), f.next().unwrap_or_default().to_uppercase());
    // Das letzte Zeichen trennt die Nachkommastellen, außer es kommt öfter vor
    let point = num.rfind(['.', ',']).filter(|i| num.matches(&num[*i..=*i]).count() == 1);
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let num = point.map_or_else(|| digits(num), |i| format!("{}.{}", digits(&num[..i]), digits(&num[i + 1..])));
    let shift = ["KB", "MB", "GB", "TB"].iter().position(|u| *u == unit).map_or(0, |i| 10 * (i + 1));
    (num.parse::<f64>().unwrap_or(0.0) * (1_u64 << shift) as f64) as i64
}

/// ```text
/// Disk 1  \Device\00000024          80 GB     PS_GPT  <Kennung>
/// 1-3     Windows (C:)     Pri,Sys  78,85 GB  NTFS    <Kennung>
/// ```
fn parse_content(out: &str) -> Result<Vec<Disk>> {
    let mut disks: Vec<(i64, Disk)> = vec![];
    for l in out.lines() {
        let f: Vec<_> = l.split('\t').map(str::trim).collect();
        let [what, name, flags, size, kind, ref rest @ ..] = f[..] else { continue };
        let numbers = what.split_once('-').and_then(|(d, n)| Some((d.parse().ok()?, n.parse().ok()?)));
        if let Some((disk, number)) = numbers {
            let (label, letter) = match name.strip_suffix(":)").and_then(|n| n.rsplit_once('(')) {
                Some((label, l)) if l.len() == 1 && l.as_bytes()[0].is_ascii_alphabetic() => (label.trim(), l.to_uppercase()),
                _ => (name, String::new()),
            };
            if disks.last().is_none_or(|(n, _)| *n != disk) {
                disks.push((disk, Disk::default()));
            }
            let part = Part {
                key: what.into(),
                number,
                label: label.into(),
                letter,
                flags: flags.into(),
                size: parse_size(size),
                fs: kind.to_lowercase().replace(' ', ""),
                guid: rest.first().copied().unwrap_or_default().into(),
            };
            if let Some((_, d)) = disks.last_mut() {
                d.parts.push(part);
            }
        } else if let Some(n) = what.rsplit_once(' ').filter(|(a, _)| !a.contains(' ')).and_then(|(_, n)| n.parse().ok()) {
            disks.push((n, Disk { size: parse_size(size), gpt: kind.to_uppercase().contains("GPT"), parts: vec![] }));
        }
    }
    ensure!(!disks.is_empty(), "das Backup enthält keine Datenträger (kein Laufwerks-Backup?)");
    Ok(disks.into_iter().map(|(_, d)| d).collect())
}

/// Aufteilung wie auf der Platte. Die Größen rundet Acronis, `exact` nennt
/// die der eingebundenen Volumes und ihren freien Platz.
fn layout(disks: &[Disk], exact: &HashMap<String, (i64, i64)>) -> Vec<PsDisk> {
    let one = |(i, d): (usize, &Disk)| {
        let mut at = MIB;
        let mut parts = vec![];
        for p in &d.parts {
            let (vsize, free) = exact.get(&p.key).copied().unwrap_or_default();
            let near = vsize > 0 && (vsize > p.size || p.size - vsize < 64 * MIB);
            let size = if near { vsize } else { p.size };
            let size = (size + MIB - 1) / MIB * MIB;
            let label = p.label.to_lowercase();
            let esp = d.gpt && p.fs == "fat32" && (p.flags.contains("Boot") || label == "system" || label.contains("efi"));
            let gpt = if esp { ESP } else { "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7" };
            parts.push(PsPart {
                number: p.number,
                offset: at,
                size,
                gpt_type: if d.gpt { gpt.into() } else { String::new() },
                mbr_type: if d.gpt {
                    0
                } else if p.readable() {
                    7
                } else if p.fs.starts_with("fat") {
                    0x0c
                } else {
                    0
                },
                active: !d.gpt && p.readable() && (p.flags.contains("Act") || p.letter.is_empty() && p.flags.contains("Boot")),
                letter: p.letter.clone(),
                fs: p.fs.clone(),
                label: p.label.clone(),
                free,
                vsize,
                guid: p.guid.clone(),
            });
            // Hinter der EFI-Partition liegt die MSR, die Acronis nicht nennt
            at += size + if esp { 16 * MIB } else { 0 };
        }
        let style = if d.gpt { "gpt" } else { "mbr" }.into();
        PsDisk {
            number: i as i64,
            size: d.size.max(at + MIB),
            style,
            model: "Acronis-Archiv".into(),
            partitions: parts,
            ..PsDisk::default()
        }
    };
    disks.iter().enumerate().map(one).collect()
}

// ---------- Einbinden ----------

#[derive(Default)]
struct Mounted {
    tool: Option<Tool>,
    letters: Vec<String>,
    own: Vec<Letter>,
}

impl Drop for Mounted {
    fn drop(&mut self) {
        self.own.clear();
        for l in &self.letters {
            let _ = self.tool.as_ref().map(|t| t.run(&["umount"], &[format!("--letter={l}")]));
        }
    }
}

fn volumes() -> HashSet<String> {
    win::devices().into_iter().filter(|d| d.to_lowercase().contains("acronisvirtualvolume")).collect()
}

fn appears(root: &str, wait: Duration) -> bool {
    let end = Instant::now() + wait;
    while fs::metadata(root).is_err() {
        if Instant::now() > end {
            return false;
        }
        sleep(Duration::from_millis(200));
    }
    true
}

/// Mit Zugangsdaten für eine Freigabe vergibt Acronis den Buchstaben in der
/// Anmeldung dieses Kontos, wo der Dienst ihn nicht sieht. Das Gerät selbst
/// sehen alle, es bekommt den Buchstaben dann noch einmal.
fn visible(letter: &str, before: &HashSet<String>) -> Result<Option<Letter>> {
    let root = format!("{letter}:\\");
    if appears(&root, Duration::from_secs(3)) {
        return Ok(None);
    }
    let now = volumes();
    let fresh: Vec<_> = now.difference(before).collect();
    let [dev] = fresh[..] else {
        bail!("von Acronis eingehängtes Laufwerk {letter}: nicht sichtbar ({} neue Acronis-Volumes)", fresh.len())
    };
    let l = Letter::new(&format!("{letter}:"), dev).with_context(|| format!("Laufwerksbuchstabe {letter}: für {dev}"))?;
    ensure!(appears(&root, Duration::from_secs(5)), "{root} ({dev}) nicht lesbar");
    Ok(Some(l))
}

pub(super) fn mount(a: &Archive, id: &str) -> Result<Imported> {
    let tool = Tool::find()?;
    let mut args = a.args(&a.archive)?;
    let list = tool.backups(&args)?;
    let b = if id.is_empty() {
        newest(&list)?
    } else {
        list.iter().find(|b| b.id.eq_ignore_ascii_case(id)).with_context(|| format!("Backup {id} ist nicht (mehr) im Archiv"))?
    };
    args.push(format!("--backup={}", b.id));
    let mut disks = tool.content(&args)?;
    let keys: Vec<_> = disks.iter().flat_map(|d| &d.parts).filter(|p| p.readable()).map(|p| p.key.clone()).collect();
    ensure!(!keys.is_empty(), "das Backup enthält kein NTFS- oder ReFS-Volume");
    let used = win::letters();
    let free: Vec<_> = ('D'..='Z').rev().filter(|c| !used.contains(c)).take(keys.len()).map(String::from).collect();
    ensure!(free.len() == keys.len(), "nicht genug freie Laufwerksbuchstaben zum Einbinden ({} gebraucht)", keys.len());
    let mut m = Mounted::default();
    let here: BTreeMap<_, _> = keys.iter().cloned().zip(free).collect();
    let mut exact = HashMap::new();
    for (key, letter) in &here {
        let before = volumes();
        tool.run(&["mount"], &[&args[..], &[format!("--volume={key}"), format!("--letter={letter}")]].concat())?;
        m.letters.push(letter.clone());
        m.tool.get_or_insert_with(|| Tool(tool.0.clone()));
        m.own.extend(visible(letter, &before).with_context(|| format!("Volume {key}"))?);
        if let Ok((total, free)) = file::space(Path::new(&format!("{letter}:\\"))) {
            exact.insert(key.clone(), (total as i64, free as i64));
        }
    }
    let system = keys.iter().find(|k| has_windows(&here[*k]));
    let (origin, mut warnings) = origin(system.map_or("", |k| &here[k]), "Backup");
    let mut taken: HashSet<_> = disks.iter().flat_map(|d| &d.parts).map(|p| p.letter.clone()).collect();
    let (mut source, mut windows) = (HashMap::new(), String::new());
    for p in disks.iter_mut().flat_map(|d| &mut d.parts) {
        let Some(at) = here.get(&p.key) else { continue };
        let is_system = Some(&p.key) == system;
        if p.letter.is_empty() {
            let first = if is_system { 'C' } else { 'D' };
            let Some(l) = (first..='Z').map(String::from).find(|l| !taken.contains(l)) else { continue };
            if !is_system {
                warnings.push(format!("Volume {:?} hatte keinen Laufwerksbuchstaben, gesichert als {l}:", p.label));
            }
            taken.insert(l.clone());
            p.letter = l;
        }
        if is_system {
            windows = format!("{}:", p.letter);
        }
        source.insert(format!("{}:", p.letter), format!("{at}:\\"));
    }
    let mut machine = foreign::machine(&layout(&disks, &exact), &windows);
    machine.firmware = if disks.iter().any(|d| d.gpt) { "uefi" } else { "bios" }.into();
    for d in &mut machine.disks {
        d.system = !windows.is_empty() && d.partitions.iter().any(|p| p.volume == windows);
    }
    let time = Timestamp::from_second(b.time).ok().filter(|_| b.time > 0);
    Ok(Imported { layout: machine, source, system: origin, warnings, time, _mount: Box::new(m) })
}

// ---------- Suchen ----------

/// Acronis benennt Ordner nach Rechnern und Plänen, deshalb zählt jeder.
const DEPTH: usize = 12;
const SKIP: [&str; 6] = ["$recycle.bin", "system volume information", "#recycle", "@recycle", ".snapshot", "#snapshot"];

struct Found {
    name: String,
    size: i64,
    modified: i64,
}

fn walk(dir: &Path, depth: usize, rep: &Report, cat: &mut Catalog, out: &mut BTreeMap<PathBuf, Vec<Found>>) -> Result<()> {
    rep.cancel.check()?;
    cat.folders += 1;
    let list = match fs::read_dir(dir) {
        Ok(l) => l,
        Err(e) => {
            cat.errors.push(format!("{}: {e}", dir.display()));
            return Ok(());
        }
    };
    let mut dirs = vec![];
    for e in list.flatten() {
        let (name, Ok(m)) = (e.file_name().to_string_lossy().into_owned(), e.metadata()) else { continue };
        if m.is_dir() {
            if depth < DEPTH && !SKIP.contains(&&*name.to_lowercase()) {
                dirs.push(e.path());
            }
        } else if m.is_file() && [".tibx", ".tib"].iter().any(|x| name.to_lowercase().ends_with(x)) {
            let modified = m.modified().ok().and_then(|t| Timestamp::try_from(t).ok()).map_or(0, Timestamp::as_second);
            out.entry(dir.into()).or_default().push(Found { name, size: m.len() as i64, modified });
        }
    }
    dirs.sort();
    dirs.iter().try_for_each(|d| walk(d, depth + 1, rep, cat, out))
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

/// Alle Archive unter einem Ort mit ihren Sicherungen.
pub fn scan(rep: &Report, a: &Archive) -> Result<Outcome> {
    let base = a.archive.trim().trim_end_matches(['\\', '/']);
    say!(rep, "Durchsuche {base} mit allen Unterordnern nach Acronis-Archiven");
    ensure!(!base.is_empty(), "kein Ordner angegeben");
    a.check()?;
    let tool = Tool::find()?;
    let _login = match net::share_of(base) {
        Some(s) if !a.share_user.is_empty() => {
            Some(net::connect(&s, &a.share_user, &a.share_password).with_context(|| format!("Anmeldung an {s}"))?)
        }
        _ => None,
    };
    let root = PathBuf::from(if base.ends_with(':') { format!("{base}\\") } else { base.into() });
    fs::metadata(&root).with_context(|| format!("{base} nicht erreichbar"))?;
    let mut cat = Catalog { path: base.into(), scanned: Timestamp::now().as_second(), ..Catalog::default() };
    let mut files = BTreeMap::new();
    walk(&root, 0, rep, &mut cat, &mut files)?;
    say!(rep, "{} Ordner durchsucht, Archivdateien in {} Ordnern", cat.folders, files.len());
    for (dir, files) in &files {
        rep.cancel.check()?;
        let rel = dir.strip_prefix(&root).unwrap_or(dir).display().to_string();
        let found = folder(&tool, a, &dir.display().to_string(), &rel, files);
        say!(rep, "{}: {} Archive", if rel.is_empty() { "(Hauptordner)" } else { &rel }, found.len());
        cat.archives.extend(found);
    }
    let broken = cat.archives.iter().filter(|a| !a.error.is_empty()).count();
    let backups: usize = cat.archives.iter().map(|a| a.backups.len()).sum();
    let mut msg = format!("{} Archive mit {backups} Backups gefunden", cat.archives.len());
    if broken > 0 {
        msg += &format!(", {broken} nicht lesbar");
    }
    for e in &cat.errors {
        say!(rep, "Nicht lesbar: {e}");
    }
    Ok(Outcome { catalog: Some(serde_json::to_value(cat)?), ..Outcome::ok(msg) })
}

fn folder(tool: &Tool, a: &Archive, dir: &str, rel: &str, files: &[Found]) -> Vec<ArchiveInfo> {
    let args: Vec<_> = [Some(format!("--loc={dir}")), a.login(), Some("--output=raw".into())].into_iter().flatten().collect();
    let names = tool.run(&["list", "archives"], &args).map(|out| parse_archives(&out));
    let error = match &names {
        Ok(n) if !n.is_empty() => String::new(),
        Ok(_) => "Acronis erkennt hier kein Archiv".into(),
        Err(e) => format!("{e:#}"),
    };
    if !error.is_empty() {
        // So steht der Ordner mit seinem Fehler in der Liste
        let one = |f: &Found| ArchiveInfo {
            path: format!("{dir}\\{}", f.name),
            folder: rel.into(),
            name: stem(&f.name).into(),
            size: f.size,
            modified: f.modified,
            error: error.clone(),
            ..ArchiveInfo::default()
        };
        return files.iter().map(one).collect();
    }
    names.unwrap_or_default().into_iter().map(|(name, kind)| archive(tool, a, dir, rel, files, name, kind)).collect()
}

fn archive(tool: &Tool, a: &Archive, dir: &str, rel: &str, files: &[Found], name: String, kind: String) -> ArchiveInfo {
    // NAME.tibx oder NAME.tib mit NAME_inc_….tib
    let low = name.to_lowercase();
    let own = |f: &&Found| stem(&f.name).to_lowercase() == low || f.name.to_lowercase().starts_with(&format!("{low}_"));
    let mine: Vec<_> = files.iter().filter(own).collect();
    let file = mine.iter().find(|f| f.name.to_lowercase() == format!("{low}.tibx")).map_or(&*name, |f| &f.name);
    let mut out = ArchiveInfo {
        path: format!("{dir}\\{file}"),
        folder: rel.into(),
        size: mine.iter().map(|f| f.size).sum(),
        modified: mine.iter().map(|f| f.modified).max().unwrap_or(0),
        kind,
        ..ArchiveInfo::default()
    };
    let r = (|| {
        let mut args = a.args(&format!("{dir}\\{name}"))?;
        let mut list = tool.backups(&args)?;
        list.sort_by_key(|b| b.time);
        out.backups = list;
        if let Ok(b) = newest(&out.backups) {
            args.push(format!("--backup={}", b.id));
            let out = tool.run(&["list", "content"], &[&args[..], &["--output=raw".into()]].concat())?;
            // Eine Sicherung von Dateien enthält keine Platten
            return Ok(parse_content(&out).unwrap_or_default());
        }
        anyhow::Ok(vec![])
    })();
    match r {
        Ok(disks) => {
            let info = |p: Part| VolumeInfo { letter: p.letter, label: p.label, fs: p.fs, size: p.size };
            out.volumes = disks.into_iter().flat_map(|d| d.parts).map(info).collect();
        }
        Err(e) => out.error = format!("{e:#}"),
    }
    out.name = name;
    debug_assert!(!name_of(&out.path).is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "01234567-89AB-CDEF-0123-456789ABCDEF";

    #[test]
    fn sizes_and_times() {
        for (s, n) in [
            ("80 GB", 80 << 30),
            ("1.024,5 MB", 1_074_266_112),
            ("1,024.5 MB", 1_074_266_112),
            ("19.588.874.240 Bytes", 19_588_874_240),
            ("", 0),
        ] {
            assert_eq!(parse_size(s), n, "{s}");
        }
        assert_eq!(parse_size("78,85 GB"), (78.85 * f64::from(1 << 30)) as i64);
        assert_eq!(parse_time("22.12.2026 14:05:00"), parse_time("12/22/2026 2:05:00 PM"));
        assert_eq!(parse_time("gestern"), 0);
    }

    #[test]
    fn names_a_stopped_service() {
        assert!(service_up("EventLog").is_ok());
        assert!(service_up("bastion-gibt-es-nicht").is_ok());
    }

    #[test]
    fn lists() {
        let raw = format!("Kopf\r\n{ID}\tfull\t\t01.12.2026 10:00:00\t1 GB\r\n{ID}\tincremental\t\t02.12.2026 10:00:00\t1 MB\r\n");
        let b = parse_backups(&raw.replace('\r', ""));
        assert_eq!((b.len(), &*newest(&b).unwrap().kind), (2, "incremental"));
        assert!(newest(&[]).is_err());
        assert_eq!(parse_archives("PC1\tdisk\theute\n  x\ty\n"), [("PC1".into(), "disk".into())]);
    }

    #[test]
    fn content() {
        let raw = format!(
            "Disk 1\t\\Device\\1\t\t80 GB\tPS_GPT\t{ID}\n1-1\tSYSTEM\tPri,Boot\t100 MB\tFAT32\t{ID}\n1-3\tWindows (C:)\tPri,Sys\t78,85 GB\tNTFS\t{ID}\n"
        );
        let d = parse_content(&raw).unwrap();
        assert_eq!((d.len(), d[0].gpt, &*d[0].parts[1].letter, &*d[0].parts[1].label), (1, true, "C", "Windows"));
        let l = layout(&d, &HashMap::from([("1-3".into(), (79 << 30, 9 << 30))]));
        let p = &l[0].partitions;
        assert_eq!((&*p[0].gpt_type, p[1].offset, p[1].size), (ESP, (1 + 100 + 16) * MIB, 79 << 30));
        assert!(parse_content("nichts").is_err());
    }
}
