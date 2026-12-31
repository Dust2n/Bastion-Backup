//! Sichert den Rechner, auf dem das Rettungssystem läuft: in eine Datei auf
//! einer Platte oder Freigabe, oder direkt auf den Server. Das installierte
//! System läuft dabei nicht, ein Agent ist nicht nötig.

#[cfg_attr(windows, path = "save/windows.rs")]
#[cfg_attr(unix, path = "save/linux.rs")]
mod os;

#[cfg(unix)]
pub use os::lock;

use super::menu::{SHORT, day, login, network, show_error};
use super::ui::{OFF, ON, Ui};
use super::{Disk, Export, cards, exports_in, gauges, span};
use crate::backup::{self, Params};
use crate::client::{Client, status};
use crate::report::{Outcome, Report, Wish};
use crate::system::{self, Source, arch};
use crate::{clock, offline, say};
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::bundle::{MIN_PASS, Reader};
use bastion_core::human;
use bastion_core::layout::{Machine, Partition};
use bastion_core::model::{Info, Snapshot, Zone};
use crossbeam_channel::{TryRecvError, bounded};
use serde::Deserialize;
use serde_json::json;
use std::any::Any;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

const GIB: i64 = 1 << 30;
const TITLE: &str = "Diesen Rechner sichern";

/// Installiertes System, das gerade nicht läuft.
pub struct Offline {
    machine: Machine,
    hostname: String,
    version: String,
    /// Zeitzone des Systems.
    zones: Vec<Zone>,
    /// Richtige Zeit in Sekunden, wenn die Uhr hier falsch gelesen wird.
    now: Option<i64>,
    /// Volume in der Sicherung → wo es hier liegt
    paths: HashMap<String, String>,
    warnings: Vec<String>,
    #[cfg(unix)]
    mounts: Box<dyn Any>,
}

impl Offline {
    fn sources(&self) -> Vec<Source> {
        let here = |s: Source| Source { path: self.paths.get(&s.key).cloned().unwrap_or_default(), ..s };
        system::sources(&self.machine).into_iter().map(here).filter(|s| !s.path.is_empty()).collect()
    }

    fn used(&self) -> i64 {
        self.sources().iter().map(|s| s.used).sum()
    }

    /// Gibt der Sicherung, was sie über das System wissen muss.
    fn describe(&self, p: &Params) -> Result<Snapshot> {
        Ok(Snapshot {
            hostname: self.hostname.clone(),
            os: self.machine.os.clone(),
            os_version: self.version.clone(),
            layout: Some(serde_json::to_value(&self.machine)?),
            warnings: self.warnings.clone(),
            ..backup::describe("", p)?
        })
    }
}

/// Laufwerk, auf dem die Datei liegen kann.
struct Place {
    /// Gerät oder Laufwerk hier.
    at: String,
    /// Als Teil des Systems in der Sicherung.
    key: Option<String>,
    label: String,
    fs: String,
    size: i64,
    free: Option<i64>,
    usb: bool,
}

/// Platte, die sich als Ziel formatieren lässt.
struct Blank {
    disk: Disk,
    usb: bool,
    /// Was jetzt darauf ist.
    content: String,
}

impl Blank {
    fn kind(&self) -> &'static str {
        if self.usb { "USB" } else { "intern" }
    }
}

/// Erreichbarer Ordner. Mit `drop` ist er wieder getrennt.
pub struct Folder {
    path: PathBuf,
    hold: Box<dyn Any + Send + Sync>,
}

// ---------- Freigaben ----------

#[derive(Debug, PartialEq)]
enum Share {
    /// Server, Freigabe und Ordner darin.
    Smb(String, String, String),
    Nfs(String),
}

impl Share {
    fn parse(address: &str) -> Result<Self> {
        let a = address.trim();
        let hint = "Adresse als \\\\server\\freigabe\\ordner eingeben";
        if !a.starts_with(['\\', '/'])
            && let Some((server, path)) = a.split_once(":/").filter(|(s, _)| !s.eq_ignore_ascii_case("smb"))
        {
            ensure!(cfg!(unix), "NFS-Freigaben kennt nur das Linux-Rettungssystem. {hint}");
            ensure!(!server.is_empty() && !server.starts_with('-'), "{hint}");
            return Ok(Self::Nfs(format!("{server}:/{path}")));
        }
        let a = a.strip_prefix("smb:").unwrap_or(a).replace('\\', "/");
        let parts: Vec<_> = a.split('/').filter(|p| !p.is_empty()).collect();
        let [server, share, ref dirs @ ..] = parts[..] else { bail!("{hint}") };
        ensure!(!parts.contains(&"..") && !parts.iter().any(|p| p.contains(',')), "{hint}");
        Ok(Self::Smb(server.into(), share.into(), dirs.join("/")))
    }
}

/// Fragt nach einer Freigabe und verbindet sie. `None`: zurück.
fn ask_share(ui: &Ui, rep: &Report, write: bool) -> Result<Option<Folder>> {
    const TITLE: &str = "Netzwerkfreigabe";
    if cards().iter().all(|c| c.v4().is_empty()) {
        network(ui, rep)?;
        ensure!(cards().iter().any(|c| !c.v4().is_empty()), "Ohne IP-Adresse ist keine Freigabe erreichbar");
    }
    let mut lines = vec!["Freigabe: \\\\server\\freigabe\\ordner".to_owned()];
    if cfg!(unix) {
        lines.push("NFS:      server:/pfad".into());
    }
    let Some(address) = ui.input(TITLE, &lines, "Adresse:", "").filter(|a| !a.is_empty()) else { return Ok(None) };
    let share = Share::parse(&address)?;
    let (mut user, mut password) = (String::new(), String::new());
    if let Share::Smb(server, ..) = &share {
        let lines = [format!("Anmelden an {server}. In einer Domäne: DOMÄNE\\benutzer")];
        let Some(u) = ui.input(TITLE, &lines, "Benutzer:", "").filter(|u| !u.is_empty()) else { return Ok(None) };
        user = u;
        password = ui.password(TITLE, "Passwort:").unwrap_or_default();
    }
    let p = ui.progress(TITLE);
    p.set(10.0, &[&format!("Verbinde mit {address} …")]);
    os::connect(&share, &user, &password, write).with_context(|| format!("{address} nicht erreichbar")).map(Some)
}

/// Exportdateien auf einer Freigabe. Sie bleibt verbunden, solange es
/// `Folder` gibt.
pub fn exports(ui: &Ui, rep: &Report) -> Result<Option<(Folder, Vec<Export>)>> {
    let Some(f) = ask_share(ui, rep, false)? else { return Ok(None) };
    let files = exports_in(&f.path);
    ensure!(!files.is_empty(), "auf der Freigabe liegt keine Exportdatei (*.bastion). Den Ordner mit der Datei angeben");
    Ok(Some((f, files.into_iter().map(|(path, size)| Export { path, size, disks: vec![] }).collect())))
}

// ---------- Ablauf ----------

pub fn start(ui: &Ui, rep: &Report) -> Result<()> {
    let Some(mut src) = find(ui, rep)? else { return Ok(()) };
    if src.hostname.is_empty() {
        let lines = ["Der Name dieses Rechners lässt sich nicht lesen.".into()];
        let Some(n) = ui.input(TITLE, &lines, "Name:", "").filter(|n| !n.is_empty()) else { return Ok(()) };
        src.hostname = n;
    }
    if !select(ui, rep, &mut src)? {
        return Ok(());
    }
    loop {
        let items = [
            ("USB-Platte oder andere Platte", "Als verschlüsselte Datei, ohne Netzwerk".into()),
            (
                "Netzwerkfreigabe",
                format!("Als verschlüsselte Datei auf ein NAS oder einen Server ({})", if cfg!(unix) { "SMB, NFS" } else { "SMB" }),
            ),
            ("Bastion-Server", format!("Direkt in den Speicher von {}", ui.server().url)),
        ];
        let lines = [format!("{} · {} · {} belegt", src.hostname, src.version, human(src.used())), "Wohin soll das Backup?".into()];
        let r = match ui.menu(TITLE, &lines, &items) {
            Some(0) => to_disk(ui, rep, &mut src),
            Some(1) => to_share(ui, rep, &src),
            Some(2) => to_server(ui, rep, &src),
            _ => return Ok(()),
        };
        match r {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => show_error(ui, Err(e)),
        }
    }
}

/// Fragt, welche Laufwerke mitkommen. Was zum Starten nötig ist, steht fest.
/// `false`: zurück.
fn select(ui: &Ui, rep: &Report, src: &mut Offline) -> Result<bool> {
    let os = &src.machine.os;
    let mut rows = vec![];
    for d in &src.machine.disks {
        for p in d.partitions.iter().flat_map(Partition::all).filter(|p| src.paths.contains_key(&p.volume)) {
            let mark = if p.boot_critical(os) { "immer" } else { ON };
            let disk = format!("{} · {} · {}", d.number, d.model, human(d.size));
            rows.push(vec![mark.into(), p.volume.clone(), p.label.clone(), human(p.used), disk]);
        }
    }
    if rows.iter().all(|r| r[0] != ON) {
        return Ok(true);
    }
    let lines = ["Leertaste: Laufwerk an- oder abwählen. Enter: weiter.".into()];
    let cols = [("", 5), ("Laufwerk", 14), ("Name", 16), ("Belegt", 10), ("Datenträger", 36)];
    if !ui.check("Was soll gesichert werden?", &lines, &cols, &mut rows) {
        return Ok(false);
    }
    let mut off: Vec<_> = rows.into_iter().filter(|r| r[0] == OFF).map(|mut r| r.swap_remove(1)).collect();
    // `/srv/a` ist in `/srv` eingehängt
    off.sort_by_key(|k| std::cmp::Reverse(k.len()));
    for k in src.machine.skip_volumes(&off).0 {
        say!(rep, "Ohne Laufwerk {k} (abgewählt)");
        src.machine.not_included.push(format!("{k} (abgewählt)"));
    }
    for k in &off {
        // Bleibt eingehängt, wenn darin ein ausgewähltes liegt
        let _ = os::release(src, k);
        src.paths.remove(k);
    }
    Ok(true)
}

fn find(ui: &Ui, rep: &Report) -> Result<Option<Offline>> {
    os::unlock(ui, rep)?;
    let p = ui.progress(TITLE);
    p.set(10.0, &["Suche das installierte System …"]);
    let all = os::systems()?;
    drop(p);
    let at = match &all[..] {
        [] => bail!("{}", os::nothing()),
        [(at, _)] => at,
        _ => {
            let rows: Vec<_> = all.iter().map(|(at, name)| vec![name.clone(), at.clone()]).collect();
            let Some(i) = ui.choose("Welches System sichern?", &[], &[("System", 44), ("Laufwerk", 24)], &rows) else { return Ok(None) };
            &all[i].0
        }
    };
    let p = ui.progress(TITLE);
    p.set(50.0, &["Lese Aufteilung und Einstellungen …"]);
    let src = os::open(at)?;
    ensure!(!src.sources().is_empty() && src.machine.disks.iter().any(|d| d.system), "{}", os::nothing());
    // Ohne Server gilt die Uhr des Rechners, gelesen wie sein eigenes System
    if !super::server_time(ui) {
        clock::set(src.now, src.zones.clone());
    }
    for w in src.warnings.iter().chain(&src.machine.not_included) {
        rep.log(w);
    }
    Ok(Some(src))
}

/// Zeigt, was wohin kommt. `false`: doch nicht.
fn agreed(ui: &Ui, src: &Offline, target: &str, free: Option<i64>) -> bool {
    let vols: Vec<_> = src.sources().iter().map(|s| format!("{} ({})", s.key, human(s.used))).collect();
    let mut lines =
        vec![format!("System:  {} · {}", src.hostname, src.version), format!("Inhalt:  {}", vols.join(", ")), format!("Ziel:    {target}")];
    if let Some(f) = free {
        lines.push(format!("Frei:    {}", human(f)));
        if f < src.used() {
            lines.push("Der Platz reicht nur, wenn sich die Daten gut verkleinern lassen.".into());
        }
    }
    for w in &src.warnings {
        lines.push(format!("Hinweis: {w}"));
    }
    for n in &src.machine.not_included {
        lines.push(format!("Ohne:    {n}"));
    }
    let items = [("Backup starten", "An diesem Rechner ändert sich nichts".into()), ("Zurück", String::new())];
    ui.menu("Zusammenfassung", &lines, &items) == Some(0)
}

/// Leer: ohne Passwort, nach Rückfrage. `None`: zurück.
fn new_password(ui: &Ui) -> Option<String> {
    const TITLE: &str = "Passwort für die Datei";
    loop {
        let p = ui.password(TITLE, &format!("Neues Passwort (mindestens {MIN_PASS} Zeichen, leer = ohne Passwort):"))?;
        let bad = if p.is_empty() {
            let lines = [
                "Jeder, der die Datei bekommt, kann ALLE Daten dieses Rechners lesen,".into(),
                "auch gespeicherte Anmeldungen und Schlüssel.".into(),
            ];
            if ui.confirm("Ohne Passwort sichern", &lines) {
                return Some(p);
            }
            continue;
        } else if p.chars().count() < MIN_PASS {
            format!("Das Passwort braucht mindestens {MIN_PASS} Zeichen.")
        } else if ui.password(TITLE, "Passwort wiederholen:")? != p {
            "Die beiden Eingaben sind verschieden.".into()
        } else {
            return Some(p);
        };
        ui.message("Passwort", &[bad], true, None);
    }
}

fn to_disk(ui: &Ui, rep: &Report, src: &mut Offline) -> Result<bool> {
    let mut places = os::places(src)?;
    places.sort_by_key(|p| !p.usb);
    let blanks = os::formattable()?;
    ensure!(!places.is_empty() || !blanks.is_empty(), "keine weitere Platte gefunden. Bitte eine USB-Platte anschließen");
    let row = |p: &Place| {
        let free = p.free.map_or("–".into(), human);
        // Buchstaben und Namen sind hier andere als im gesicherten System
        let own = p.key.as_ref().filter(|k| **k != p.at).map_or_else(String::new, |k| format!(" (dort {k})"));
        vec![format!("{}{own}", p.at), p.label.clone(), if p.usb { "USB" } else { "intern" }.into(), p.fs.clone(), human(p.size), free]
    };
    let blank =
        |b: &Blank| vec![b.disk.model.clone(), "Neu formatieren".into(), b.kind().into(), "–".into(), human(b.disk.size), "–".into()];
    let rows: Vec<_> = places.iter().map(row).chain(blanks.iter().map(blank)).collect();
    let cols = [("Laufwerk/Platte", 24), ("Name", 20), ("Art", 6), ("Format", 6), ("Größe", 10), ("Frei", 10)];
    let mut lines = vec!["Die Datei kommt ins Hauptverzeichnis. Vorhandenes bleibt.".into()];
    if !blanks.is_empty() {
        lines.push("Nur „Neu formatieren“ löscht vorher die ganze Platte.".into());
    }
    let Some(i) = ui.choose("Ziel wählen", &lines, &cols, &rows) else { return Ok(false) };
    let made;
    let place = if let Some(p) = places.get(i) {
        p
    } else {
        let Some(p) = format_disk(ui, rep, &blanks[i - places.len()])? else { return Ok(false) };
        made = p;
        &made
    };
    let fat = ["fat32", "vfat", "fat"].contains(&&*place.fs.to_lowercase());
    ensure!(!fat || src.used() < 4 * GIB, "FAT32 nimmt nur Dateien bis 4 GB. Bitte eine Platte mit NTFS oder exFAT verwenden");
    if let Some(k) = &place.key {
        let mut m = src.machine.clone();
        let (_, kept) = m.skip_volumes(std::slice::from_ref(k));
        ensure!(kept.is_empty(), "{k} gehört zum System und kann nicht selbst das Ziel sein");
        let lines = [format!("{k} ist Teil dieses Rechners. Als Ziel wird es selbst NICHT mitgesichert.")];
        if !ui.confirm("Ziel gehört zum Rechner", &lines) {
            return Ok(false);
        }
        src.machine = m;
        src.warnings.push(format!("{k} war das Ziel und ist nicht enthalten"));
        os::release(src, k)?;
    }
    let folder = os::attach(place)?;
    let free = os::free(&folder.path);
    to_file(ui, rep, src, folder, &format!("{} {}", place.at, place.label), free)
}

/// Macht aus einer ganzen Platte ein leeres Ziel. `None`: zurück.
fn format_disk(ui: &Ui, rep: &Report, b: &Blank) -> Result<Option<Place>> {
    const TITLE: &str = "Platte formatieren";
    let name = format!("{} · {} · {}", b.disk.model, b.kind(), human(b.disk.size));
    let lines = [
        format!("Platte:  {name}"),
        format!("Serie:   {}", b.disk.serial),
        format!("Inhalt:  {}", b.content),
        String::new(),
        "ALLE DATEN auf dieser Platte werden gelöscht!".into(),
    ];
    if !ui.confirm(TITLE, &lines) {
        return Ok(None);
    }
    let p = ui.progress(TITLE);
    p.set(30.0, &[&format!("Formatiere {name} …")]);
    // Seit der Auswahl kann jemand umgesteckt haben
    let same =
        |n: &Blank| (&n.disk.path, &n.disk.serial, n.disk.size) == (&b.disk.path, &b.disk.serial, b.disk.size) && n.content == b.content;
    ensure!(os::formattable()?.iter().any(same), "{name} hat sich geändert. Bitte noch einmal auswählen");
    let place = os::format(b).with_context(|| format!("{name} lässt sich nicht formatieren"))?;
    say!(rep, "Platte formatiert: {name}");
    Ok(Some(place))
}

fn to_share(ui: &Ui, rep: &Report, src: &Offline) -> Result<bool> {
    let Some(folder) = ask_share(ui, rep, true)? else { return Ok(false) };
    let (target, free) = (folder.path.display().to_string(), os::free(&folder.path));
    to_file(ui, rep, src, folder, &target, free)
}

fn to_file(ui: &Ui, rep: &Report, src: &Offline, folder: Folder, target: &str, free: Option<i64>) -> Result<bool> {
    if !agreed(ui, src, target, free) {
        return Ok(false);
    }
    let Some(pass) = new_password(ui) else { return Ok(false) };
    let rep = rep.next(0);
    let p = Params { kind: "image".into(), ..Params::default() };
    let snap = src.describe(&p)?;
    let info = Info { zones: src.zones.clone(), ..Info::of(&snap) };
    let begun = Instant::now();
    let r = watched(ui, &rep, &src.hostname, || {
        offline::write(&folder.path, &pass, &info, |store| backup::save(store, &rep, &p, snap, &src.sources(), None, Some("offline")))
    });
    let (file, out) = r.context("Backup fehlgeschlagen")?;
    rep.log(&out.message);
    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut lines = vec![
        format!("{name} ({})", human(file.metadata().map_or(0, |m| m.len()) as i64)),
        out.message,
        format!("Dauer {}", span(begun.elapsed())),
    ];
    let items =
        [("Datei prüfen", "Liest alles noch einmal und vergleicht die Prüfsummen".into()), ("Fertig", "Zurück zum Hauptmenü".to_owned())];
    while ui.menu("Backup fertig", &lines, &items) == Some(0) {
        let p = ui.progress("Datei prüfen");
        let r = Reader::open(&file.to_string_lossy(), &pass).and_then(|r| r.verify(|done| p.set(done, &[&name])));
        drop(p);
        lines.truncate(3);
        lines.push(match r {
            Ok(_) => "Geprüft: Die Datei ist vollständig und lesbar.".into(),
            Err(e) => format!("FEHLER bei der Prüfung: {e:#}"),
        });
    }
    os::detach(folder).context("Ziel nicht vollständig geschrieben, Datei bitte prüfen")?;
    Ok(true)
}

/// Führt `f` aus und zeigt dabei den Stand.
fn watched<T>(ui: &Ui, rep: &Report, name: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let begun = Instant::now();
    thread::scope(|s| {
        let (stop, stopped) = bounded::<()>(0);
        s.spawn(move || {
            let title = format!("Sichere {name}");
            let mut view = ui.progress(&title);
            while stopped.try_recv() == Err(TryRecvError::Empty) {
                if view.escaped(Duration::from_millis(500)) && !rep.cancel.is_set() {
                    drop(view);
                    if ui.confirm("Backup abbrechen", &["Was bisher gesichert ist, wird verworfen.".into()]) {
                        rep.log("Abbruch am Rettungssystem");
                        rep.cancel.set();
                    }
                    view = ui.progress(&title);
                }
                let p = rep.peek();
                let secs = begun.elapsed().as_secs_f64();
                let rate = p.bytes as f64 / secs.max(1.0);
                let [state, times] = gauges("Gesichert", p.bytes, p.total, p.files, rate, begun);
                view.set(p.percent, &[&state, &times, &p.message]);
            }
        });
        let r = f();
        drop(stop);
        r
    })
}

// ---------- Auf den Server ----------

#[derive(Deserialize, Default)]
#[serde(default)]
struct Known {
    id: String,
    hostname: String,
    os: String,
    #[serde(deserialize_with = "bastion_core::model::nullable")]
    os_version: String,
    last_backup: i64,
    removed: i64,
    #[serde(deserialize_with = "bastion_core::model::nullable")]
    hardware: Device,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Device {
    model: String,
    serial: String,
}

impl Known {
    /// Unterscheidet gleichnamige Systeme.
    fn device(&self) -> String {
        let h = &self.hardware;
        [&*h.model, &*h.serial].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ")
    }
}

fn to_server(ui: &Ui, rep: &Report, src: &Offline) -> Result<bool> {
    let hint = "Anmelden mit einem Bastion-Benutzer (Rolle Administrator oder Backup-Operator).";
    let Some((server, c)) = login(ui, hint, true)? else { return Ok(false) };
    let mut known: Vec<Known> = c.get_json::<Option<_>>("/api/agents", SHORT)?.unwrap_or_default();
    known.retain(|k| k.removed == 0 && k.os == src.machine.os && k.hostname.eq_ignore_ascii_case(&src.hostname));
    let mut agent = String::new();
    if !known.is_empty() {
        let last = |k: &Known| if k.last_backup > 0 { day(k.last_backup) } else { "–".into() };
        let mut rows: Vec<_> = known.iter().map(|k| vec![k.hostname.clone(), k.device(), k.os_version.clone(), last(k)]).collect();
        rows.push(vec!["Neues System".into(), "eigener Eintrag".into(), String::new(), String::new()]);
        let lines = ["Ein System mit diesem Namen gibt es schon. Gehört das Backup dazu?".into()];
        let cols = [("System", 20), ("Gerät", 36), ("Betriebssystem", 30), ("Letztes Backup", 16)];
        let Some(i) = ui.choose("System wählen", &lines, &cols, &rows) else { return Ok(false) };
        agent = known.get(i).map(|k| k.id.clone()).unwrap_or_default();
    }
    if !agreed(ui, src, &server.url, None) {
        return Ok(false);
    }
    #[derive(Deserialize)]
    struct Begun {
        job_id: i64,
        token: String,
        params: Params,
    }
    let macs: Vec<_> = cards().into_iter().map(|c| c.mac).collect();
    let body = json!({"agent_id": agent, "hostname": src.hostname, "os": src.machine.os, "os_version": src.version, "arch": arch(),
        "macs": macs, "layout": src.machine});
    let begun: Option<Begun> = c.post("/api/rescue/backup", &body, SHORT).map_err(|e| match status(&e) {
        Some(404 | 405 | 501) => anyhow!("Dieser Bastion-Server ist zu alt dafür. Bitte zuerst den Server aktualisieren"),
        _ => e,
    })?;
    let b = begun.context("leere Antwort")?;
    let c = Client::new(&server.url, &server.fingerprint, format!("backup:{}", b.token))?;
    let (rep, start) = (rep.next(b.job_id), Instant::now());
    let r = watched(ui, &rep, &src.hostname, || reported(&c, &rep, || send(&c, &rep, src, &b.params, agent.is_empty())));
    let mut out = match r {
        Ok(o) => o,
        Err(e) if rep.cancel.is_set() => Outcome { message: format!("abgebrochen: {e:#}"), ..Outcome::default() },
        Err(e) => Outcome { message: format!("{e:#}"), ..Outcome::default() },
    };
    out.log = rep.take().log;
    let mut told = Ok(());
    for n in 0..5 {
        sleep(Duration::from_secs(n));
        told = c.tell(&format!("/api/agent/jobs/{}/result", b.job_id), &out, Duration::from_secs(300));
        if told.is_ok() {
            break;
        }
    }
    ensure!(out.success, "Backup fehlgeschlagen: {}", out.message);
    told.context("Die Daten sind auf dem Server, aber das Ergebnis kam nicht an")?;
    let lines = [format!("{} liegt auf {}.", src.hostname, server.url), out.message, format!("Dauer {}", span(start.elapsed()))];
    ui.message("Backup fertig", &lines, false, None);
    Ok(true)
}

/// Meldet dem Server den Stand, solange `f` läuft, und hört auf seinen Abbruch.
fn reported<T>(c: &Client, rep: &Report, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let path = format!("/api/agent/jobs/{}/progress", rep.job);
    thread::scope(|s| {
        let (stop, stopped) = bounded::<()>(0);
        s.spawn(move || {
            while stopped.recv_timeout(Duration::from_secs(3)).is_err_and(|e| e.is_timeout()) {
                if let Ok(Some(w)) = c.post::<Wish>(&path, &rep.take(), Duration::from_secs(60)) {
                    rep.obey(&w);
                    rep.obey_cancel(&w);
                }
            }
        });
        let r = f();
        drop(stop);
        r
    })
}

fn send(c: &Client, rep: &Report, src: &Offline, p: &Params, first: bool) -> Result<Outcome> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Space {
        error: String,
        warning: String,
    }
    let body = json!({"need": src.used(), "full": first});
    let space = c.post::<Space>(&format!("/api/agent/jobs/{}/space", rep.job), &body, Duration::from_secs(60));
    let space = space.unwrap_or_default().unwrap_or_default(); // sonst bricht der Server rechtzeitig ab
    ensure!(space.error.is_empty(), "{}", space.error);
    if !space.warning.is_empty() {
        rep.log(&space.warning);
    }
    say!(rep, "{} ({}) wird im Rettungssystem gesichert", src.hostname, src.version);
    backup::save(Arc::new(c.clone()), rep, p, src.describe(p)?, &src.sources(), None, Some("offline"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_address() {
        let smb = |a, b, c: &str| Share::Smb(String::from(a), String::from(b), c.into());
        assert_eq!(Share::parse(r"\\nas\daten").unwrap(), smb("nas", "daten", ""));
        assert_eq!(Share::parse("//192.0.2.4/daten/pc 1/neu/ ").unwrap(), smb("192.0.2.4", "daten", "pc 1/neu"));
        assert_eq!(Share::parse("smb://nas/daten").unwrap(), smb("nas", "daten", ""));
        assert!(["", "nas", r"\\nas", r"\\nas\daten\..\x", r"\\nas\da,ro", "-o:/x"].iter().all(|a| Share::parse(a).is_err()));
        assert_eq!(Share::parse("nas:/export/a").ok(), cfg!(unix).then(|| Share::Nfs("nas:/export/a".into())));
    }
}
