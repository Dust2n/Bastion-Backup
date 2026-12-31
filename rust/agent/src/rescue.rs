//! Rettungssystem: spielt ein ganzes System oder die Platten einer VM auf die
//! Platten dieses Rechners zurück.
//!
//! Es startet vom Rettungsmedium, über das Netzwerk, aus dem laufenden System
//! oder in einer neuen VM. Woher der Auftrag kommt, regelt `menu`.

mod menu;
#[cfg_attr(windows, path = "rescue/windows.rs")]
#[cfg_attr(unix, path = "rescue/linux.rs")]
mod os;
mod save;
mod ui;
mod vm;

use crate::client::{Client, Store, status};
use crate::hardware::{self, HardwareDisk};
use crate::report::{Log, Outcome, Report, Wish};
use crate::restore;
use crate::system::{Nic, nics, uefi};
use crate::{VERSION, clock, say};
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::bundle::Reader;
use bastion_core::layout::{self, Machine, Partition, Planned};
use bastion_core::model::{Id, Snapshot, Zone, nullable};
use bastion_core::{bundle, human};
use crossbeam_channel::bounded;
use os::{Job, Mounts};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use ui::{Progress, Server, Ui};

/// Netz des Rechners, bevor er neu gestartet hat.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Net {
    mac: String,
    dhcp: bool,
    #[serde(deserialize_with = "nullable")]
    ips: Vec<String>,
    gateway: String,
    #[serde(deserialize_with = "nullable")]
    dns: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Ticket {
    /// Das Rettungssystem läuft in der neuen VM und füllt ihre Platten.
    image_vm: bool,
    hypervisor: String,
    server: String,
    fingerprint: String,
    token: String,
    job_id: i64,
    snapshot_id: String,
    disk_serial: String,
    disk_size: i64,
    #[serde(deserialize_with = "nullable")]
    network: Vec<Net>,
}

/// Platte dieses Rechners.
#[derive(Default, Clone)]
pub struct Disk {
    number: usize,
    path: String,
    /// Name für Nachweise.
    name: String,
    size: i64,
    serial: String,
    model: String,
}

impl Disk {
    fn is_virtual(&self) -> bool {
        let m = self.model.to_lowercase();
        ["virtual disk", "virtual hd", "virtual sata hard drive", "qemu harddisk"].iter().any(|e| m.ends_with(e))
    }
}

/// Exportdatei auf einer Platte dieses Rechners.
pub struct Export {
    path: PathBuf,
    size: u64,
    /// Die Platten, auf denen sie liegt.
    disks: Vec<String>,
}

/// Exportdateien in einem Ordner und den Ordnern direkt darin.
fn exports_in(dir: &Path) -> Vec<(PathBuf, u64)> {
    let list = |d: &Path| fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let top = list(dir);
    let mut files: Vec<_> = top.iter().filter(|p| p.is_dir()).flat_map(|p| list(p)).collect();
    files.extend(top);
    files.retain(|p| p.extension().is_some_and(|e| e == "bastion") && p.is_file() && File::open(p).is_ok_and(bundle::is_bundle));
    files.sort();
    files.into_iter().map(|p| (p.metadata().map_or(0, |m| m.len()), p)).map(|(n, p)| (p, n)).collect()
}

/// Netzwerkkarten mit eigener Adresse.
fn cards() -> Vec<Nic> {
    nics().into_iter().filter(|n| !n.mac.is_empty()).collect()
}

static SERVER_VERSION: OnceLock<String> = OnceLock::new();

/// Hinweis, wenn dieses Rettungssystem nicht zum Server passt. Ein eigenes
/// Fenster, weil auf kleinen Bildschirmen sonst die Löschwarnung herausfiele.
fn warn_outdated(ui: &Ui) {
    if let Some(v) = SERVER_VERSION.get().filter(|v| !v.is_empty() && *v != VERSION) {
        let lines =
            ["Dieses Rettungssystem ist nicht aktuell.".to_owned(), format!("Rettungssystem: {VERSION}"), format!("Server:         {v}")];
        ui.message("Hinweis", &lines, false, None);
    }
}

/// Fragt den Server nach der Uhrzeit und seiner Version. Liefert, ob er antwortet.
fn sync_clock(s: &Server) -> bool {
    #[derive(Deserialize)]
    struct Time {
        now: i64,
        zones: Vec<Zone>,
        #[serde(default)]
        version: String,
    }
    let ask = |c: Client| c.get_json::<Time>("/api/rescue/time", Duration::from_secs(6));
    match Client::new(&s.url, &s.fingerprint, String::new()).and_then(ask) {
        Ok(t) => {
            clock::set(Some(t.now), t.zones);
            _ = SERVER_VERSION.set(t.version);
            true
        }
        Err(e) => status(&e).is_some(),
    }
}

/// Steht in der Umgebung der neuen Fassung, damit sie nicht noch einmal sucht.
const RENEWED: &str = "BASTION_RESCUE_RENEWED";

/// Holt die Fassung, die der Server bereitstellt, und startet damit neu. So
/// bleibt ein einmal geschriebener USB-Stick aktuell. Klappt es nicht, geht es
/// mit der vorhandenen weiter.
fn renew(ui: &Ui, rep: &Report, s: &Server) {
    // Ohne Fingerabdruck wäre nicht sicher, woher das Programm kommt
    let known = !s.url.is_empty() && !s.fingerprint.is_empty();
    if !known || !os::in_rescue() || std::env::var_os(RENEWED).is_some() {
        return;
    }
    if let Err(e) = fetch_newer(ui, rep, s) {
        say!(rep, "Rettungssystem bleibt bei {VERSION}: {e:#}");
    }
}

fn fetch_newer(ui: &Ui, rep: &Report, s: &Server) -> Result<()> {
    let c = Client::new(&s.url, &s.fingerprint, String::new())?;
    let get = |name: &str, time| c.send(Method::GET, &format!("/dl/agents/{}/{name}", os::PLATFORM), None, Duration::from_secs(time));
    let ask = || Ok(get("VERSION", 5)?.text()?.trim().to_owned());
    let p = ui.progress("Verbinde mit dem Server");
    p.set(0.0, &["Suche nach einer neueren Fassung des Rettungssystems"]);
    // Direkt nach dem Start ist das Netz manchmal noch nicht ganz bereit
    let mut n = 0;
    let version = loop {
        match ask() {
            Err(e) if n < 3 && status(&e).is_none() => n += 1,
            r => break r?,
        }
        sleep(Duration::from_secs(2));
    };
    drop(p);
    if version == VERSION || version.is_empty() {
        return Ok(());
    }
    say!(rep, "Hole das Rettungssystem {version} vom Server");
    let p = ui.progress("Rettungssystem wird aktualisiert");
    p.set(0.0, &[&format!("{VERSION} → {version}")]);
    let own = std::env::current_exe()?;
    let new = own.with_file_name(format!("neu-{}", os::PROGRAM));
    let mut f = File::create(&new)?;
    get(os::PROGRAM, 300)?.copy_to(&mut f)?;
    f.sync_all()?;
    drop(f);
    drop(p);
    os::executable(&new)?;
    let out = Command::new(&new).arg("version").output()?;
    ensure!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(&version), "die neue Fassung startet nicht");
    ui.close();
    os::replace(Command::new(&new).args(std::env::args_os().skip(1)).env(RENEWED, "1"))
}

/// Gibt der Server die Zeit vor?
fn server_time(ui: &Ui) -> bool {
    let s = ui.server();
    !s.url.is_empty() && cards().iter().any(|c| !c.v4().is_empty()) && sync_clock(&s)
}

/// Woher die Blöcke kommen.
enum Source {
    Server(Client),
    /// `share` hält die Freigabe offen, auf der die Datei liegt.
    File {
        file: Box<Reader>,
        disks: Vec<String>,
        _share: Option<save::Folder>,
    },
}

impl Source {
    fn get(&self, id: &Id) -> Result<Vec<u8>> {
        match self {
            Self::Server(c) => c.get(id),
            Self::File { file, .. } => file.get(id),
        }
    }
}

/// Was zurückgespielt wird.
struct Order {
    ticket: Ticket,
    source: Source,
    snap: Snapshot,
    /// Die VM, wenn es keine Sicherung eines ganzen Systems ist.
    volume: String,
}

/// Was geschrieben wurde, für den Nachweis.
#[derive(Default)]
struct Record {
    disks: Vec<HardwareDisk>,
    items: Vec<String>,
    files: i64,
    bytes: i64,
    source: Option<Value>,
    /// Im Backup steckt kein Agent, die VM braucht also keine Kennung.
    agentless: bool,
}

struct Session<'a> {
    ui: &'a Ui,
    rep: &'a Report,
    order: &'a Order,
    /// Es sitzt niemand davor.
    auto: bool,
    begun: Instant,
    record: Record,
}

fn span(d: Duration) -> String {
    match d.as_secs() {
        s @ 0..60 => format!("{s} s"),
        s @ 60..3600 => format!("{} min {} s", s / 60, s % 60),
        s => format!("{} h {} min", s / 3600, s / 60 % 60),
    }
}

/// Stand, Tempo und Zeiten in festen Spalten: Beim Zählen verschiebt sich
/// nichts. Passt in 68 Zeichen, mehr hat ein schmaler Bildschirm nicht.
fn gauges(what: &str, done: i64, total: i64, files: i64, rate: f64, begun: Instant) -> [String; 2] {
    let clock = |s: u64| format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    let left = (total - done).max(0) as f64 / rate;
    let left = if left < 360_000.0 { clock(left as u64) } else { "–".into() };
    let speed = format!("{}/s", human(rate as i64));
    // VM-Platten haben keine Dateien
    let files = if files > 0 { files.to_string() } else { "–".into() };
    [
        format!("{what:<10}{:>12}  Gesamt   {:>10}  Dateien  {files:>10}", human(done), human(total)),
        format!("Tempo     {speed:>12}  Restzeit {left:>10}  Laufzeit {:>10}", clock(begun.elapsed().as_secs())),
    ]
}

/// Zeigt beim Schreiben Stand, Tempo und Restzeit.
struct Meter<'a> {
    rep: &'a Report,
    view: &'a Progress<'a>,
    begun: Instant,
    total: i64,
    last: (Instant, i64),
    rate: f64,
}

impl<'a> Meter<'a> {
    fn new(s: &Session<'a>, view: &'a Progress<'a>, total: i64) -> Self {
        Self { rep: s.rep, view, begun: s.begun, total, last: (Instant::now(), 0), rate: 0.0 }
    }

    /// Vor und nach dem Schreiben gibt es auch etwas zu tun.
    fn percent(&self, done: i64) -> f64 {
        if self.total > 0 { 3.0 + 93.0 * (done as f64 / self.total as f64).min(1.0) } else { 50.0 }
    }

    fn step(&self, done: i64, text: &str) {
        step(self.rep, self.view, self.percent(done), text);
    }

    fn show(&mut self, what: &str, files: i64, done: i64) {
        let passed = self.last.0.elapsed().as_secs_f64();
        if passed < 1.0 {
            return;
        }
        let now = (done - self.last.1) as f64 / passed;
        self.rate = if self.rate == 0.0 { now } else { 0.7 * self.rate + 0.3 * now };
        self.last = (Instant::now(), done);
        let line = format!("{what} · {} von {}", human(done), human(self.total));
        let speed = format!("{}/s", human(self.rate as i64));
        let [state, times] = gauges("Fertig", done, self.total, files, self.rate, self.begun);
        self.view.set(self.percent(done), &[&state, &times, what]);
        self.rep.update(|p| {
            (p.percent, p.files, p.bytes, p.total) = (self.percent(done), files, done, self.total);
            p.message = format!("{line} · {speed}");
        });
    }
}

/// Hier merkt sich Windows misslungene Starts. Lief der gesicherte Rechner beim
/// Ausschalten noch, käme sonst statt Windows eine Fehlerseite.
const BOOT_LOG: &str = "bootstat.dat";

fn forget_failed_boots(file: &Path) -> std::io::Result<()> {
    let mut f = File::options().read(true).write(true).open(file)?;
    let mut b = [0; 0x31];
    f.read_exact(&mut b)?;
    (b[0x0a], b[0x0b]) = (1, 1); // letzter Start und letztes Ausschalten in Ordnung
    if b[0] == 200 {
        b[0x30] = 0; // Versuche seit dem letzten gelungenen Start
    }
    f.rewind()?;
    f.write_all(&b)
}

fn step(rep: &Report, view: &Progress, percent: f64, text: &str) {
    rep.log(text);
    view.set(percent, &[text]);
    rep.update(|p| (p.percent, p.message) = (percent, text.into()));
}

/// Gesicherte Laufwerke auf einer Platte.
fn saved(d: &layout::Disk) -> impl Iterator<Item = &Partition> {
    d.partitions.iter().flat_map(Partition::all).filter(|p| !p.volume.is_empty())
}

/// Die Platte mit dem System und die übrigen mit gesicherten Laufwerken.
fn system_and_more(m: &Machine) -> Result<(&layout::Disk, Vec<&layout::Disk>)> {
    let at = m.disks.iter().position(|d| saved(d).any(|p| p.role == "system")).context("System-Volume nicht im Backup gefunden")?;
    let more = m.disks.iter().enumerate().filter(|(i, d)| *i != at && saved(d).next().is_some());
    Ok((&m.disks[at], more.map(|(_, d)| d).collect()))
}

fn names(d: &layout::Disk) -> String {
    saved(d).map(|p| &*p.volume).collect::<Vec<_>>().join(", ")
}

/// Von Datenplatten startet nichts. Was nicht in eine MBR passt, bekommt GPT.
fn fit_table(d: &mut layout::Disk, size: i64) -> Result<()> {
    if d.style != "mbr" || size >= 2 << 40 || d.plan(size)?.len() > 4 {
        d.style = "gpt".into();
    }
    Ok(())
}

/// Windows startet auch auf einem Rechner mit anderer Firmware, wenn die
/// Aufteilung dazu passt.
fn adapt(d: &mut layout::Disk, uefi: bool) {
    let part = |offset, size, role: &str, fs: &str| Partition { offset, size, role: role.into(), fs: fs.into(), ..Partition::default() };
    d.style = if uefi { "gpt" } else { "mbr" }.into();
    if !uefi {
        d.partitions.retain(|p| p.role != "esp" && p.role != "msr");
        return;
    }
    let has_esp = d.partitions.iter().any(|p| p.role == "esp");
    d.partitions.retain(|p| p.role != "boot" || !p.volume.is_empty()); // „System-reserviert“ eines BIOS
    if !has_esp {
        d.partitions.splice(..0, [part(-2, 260 << 20, "esp", "fat32"), part(-1, 16 << 20, "msr", "")]);
    }
}

/// Linux bringt nur den Bootloader für seine bisherige Firmware mit. Das muss
/// auffallen, solange noch nichts gelöscht ist.
fn same_start(d: &layout::Disk, uefi: bool) -> Result<()> {
    let has = |role: &str| d.partitions.iter().any(|p| p.role == role);
    let (fits, old, new) = if uefi { (has("esp"), "BIOS", "UEFI") } else { (d.style == "mbr" || has("biosboot"), "UEFI", "BIOS") };
    ensure!(
        fits,
        "das gesicherte Linux startet nur mit {old}, dieser Rechner läuft gerade mit {new}. Bitte in den \
         Firmware-Einstellungen auf {old} umstellen und das Rettungsmedium neu starten"
    );
    Ok(())
}

/// Findet zu jeder Platte der Sicherung die leere Platte gleicher Größe.
fn match_disks<'a>(src: &[layout::Disk], there: &'a [Disk]) -> Result<Vec<&'a Disk>> {
    let one = |d: &layout::Disk| {
        let mut fit = there.iter().filter(|t| t.size == d.size);
        fit.next().filter(|_| fit.next().is_none()).with_context(|| format!("Datenträger {} nicht eindeutig zuordenbar", d.number))
    };
    let out = src.iter().map(one).collect::<Result<Vec<_>>>()?;
    ensure!(out.iter().enumerate().all(|(i, a)| out[..i].iter().all(|b| a.number != b.number)), "Zwei Datenträger sind gleich groß");
    Ok(out)
}

/// Die neue Aufteilung als kleine Zeichnung.
fn drawing(plan: &[Planned], size: i64) -> Vec<String> {
    let line = |p: &Planned| {
        let role = match &*p.source.role {
            "esp" => "EFI",
            "msr" => "MSR",
            "boot" => "Boot",
            "swap" => "Swap",
            "biosboot" => "BIOS-Boot",
            "lvm" => "LVM",
            _ => "",
        };
        let name = if p.source.volume.is_empty() { role } else { &p.source.volume };
        let bar = "█".repeat(((p.size as f64 / size as f64 * 30.0) as usize).max(1));
        let used = if p.source.used > 0 { format!("belegt {}", human(p.source.used)) } else { String::new() };
        format!("  {name:<9} {:<6} {:>10}  {bar} {used}", p.source.fs, human(p.size))
    };
    plan.iter().map(line).collect()
}

impl Session<'_> {
    /// Platten, die infrage kommen: nie die, von der die Sicherung kommt.
    fn disks(&self) -> Result<Vec<Disk>> {
        let mut all = os::disks().context("Datenträger auflisten")?;
        if let Source::File { disks, .. } = &self.order.source {
            all.retain(|d| !disks.contains(&d.path));
            let hint = "die Exportdatei liegt auf dem einzigen Datenträger dieses Rechners. Bitte auf einen anderen kopieren";
            ensure!(!all.is_empty(), hint);
        }
        Ok(all)
    }

    /// Lässt eine Platte auswählen, die groß genug ist. Die mit der
    /// Seriennummer `old` steht oben. `None`: keine gewählt.
    fn pick(&self, title: &str, lines: &[String], disks: &[Disk], need: i64, old: &str) -> Option<Disk> {
        let same = |d: &Disk| !old.trim().is_empty() && d.serial.eq_ignore_ascii_case(old.trim());
        let mut disks: Vec<_> = disks.iter().collect();
        disks.sort_by_key(|d| !same(d));
        let row = |d: &&Disk| {
            let serial = if d.serial.is_empty() { "–" } else { &d.serial };
            let fits = match d.size < need {
                true => "zu klein",
                false if same(d) => "bisherige",
                false => "passt",
            };
            vec![d.number.to_string(), human(d.size), d.model.clone(), serial.into(), fits.into()]
        };
        let rows: Vec<_> = disks.iter().map(row).collect();
        if rows.is_empty() {
            return None;
        }
        let cols = [("Nr.", 4), ("Größe", 10), ("Modell", 28), ("Seriennummer", 18), ("Status", 9)];
        loop {
            let d = disks[self.ui.choose(title, lines, &cols, &rows)?];
            if d.size >= need {
                return Some(d.clone());
            }
            let text = format!("Datenträger {} hat {}, benötigt werden mindestens {}.", d.number, human(d.size), human(need));
            self.ui.message("Zu klein", &[text], true, None);
        }
    }

    fn choose_disk(&self, disks: &[Disk], need: i64, old: &str) -> Result<Disk> {
        let t = &self.order.ticket;
        let serial = |d: &&Disk| !t.disk_serial.trim().is_empty() && d.serial.eq_ignore_ascii_case(t.disk_serial.trim());
        if let Some(d) = disks.iter().find(serial) {
            return Ok(d.clone());
        }
        if self.auto {
            let fit: Vec<_> = disks.iter().filter(|d| d.size >= need).collect();
            // Virtuelle Platten haben oft keine Seriennummer
            let same: Vec<_> = fit.iter().filter(|d| t.disk_serial.is_empty() && d.size == t.disk_size).collect();
            return match (&fit[..], &same[..]) {
                ([d], _) => Ok((*d).clone()),
                (_, [d]) => Ok((**d).clone()),
                _ => bail!("Zieldatenträger nicht eindeutig (Seriennummer {:?}, {} passende Datenträger)", t.disk_serial, fit.len()),
            };
        }
        let lines = ["Auf diesen Datenträger wird das Image geschrieben.".into(), format!("Benötigt mindestens {}.", human(need))];
        self.pick("Zieldatenträger wählen", &lines, disks, need, old).context("vom Benutzer abgebrochen")
    }

    /// Fragt zu jeder weiteren Platte der Sicherung, wohin sie soll. Ohne
    /// Bedienung bleiben die Datenplatten dieses Rechners, wie sie sind.
    fn choose_more(&self, more: Vec<layout::Disk>, mut free: Vec<Disk>) -> Result<Vec<(layout::Disk, Disk)>> {
        let mut out = vec![];
        for mut d in more {
            let (names, need) = (names(&d), d.required());
            let lines = [
                format!("Auch {names} ist im Backup. Bisher: {} {} ({}).", d.model, d.serial, human(d.size)),
                format!("Auf den gewählten Datenträger wird {names} geschrieben. Benötigt mindestens {}.", human(need)),
                format!("Esc: {names} nicht zurückspielen, die übrigen Datenträger bleiben unverändert."),
            ];
            let fits = !self.auto && free.iter().any(|f| f.size >= need);
            let picked = fits.then(|| self.pick(&format!("Weitere Platte: {names}"), &lines, &free, need, &d.serial)).flatten();
            let Some(t) = picked else {
                let why = if self.auto || fits { "" } else { ": kein passender Datenträger frei" };
                say!(self.rep, "{names} wird nicht zurückgespielt{why}");
                continue;
            };
            free.retain(|f| f.number != t.number);
            fit_table(&mut d, t.size)?;
            out.push((d, t));
        }
        Ok(out)
    }

    /// Kommen die Daten an? Danach erst wird etwas gelöscht.
    fn check_source(&self) -> Result<()> {
        let first = self.order.snap.volumes.iter().filter_map(|v| v.tree.first());
        first.map(|id| self.order.source.get(id)).try_for_each(|r| r.map(drop)).context("Backup-Daten nicht abrufbar")
    }

    fn wrote(&mut self, d: &Disk) {
        let (name, model, serial) = (d.name.clone(), d.model.clone(), d.serial.clone());
        self.record.disks.push(HardwareDisk { name, model, serial, size: d.size });
    }

    fn restore(&mut self) -> Result<()> {
        let (order, rep) = (self.order, self.rep);
        let snap = &order.snap;
        let when = clock::date(&snap.time);
        say!(rep, "Backup {} von {} ({when})", snap.id, snap.hostname);
        if order.ticket.image_vm {
            return self.guest();
        }
        if snap.kind == "vm" {
            return self.vm();
        }
        os::supports(&snap.os).with_context(|| snap.hostname.clone())?;
        let machine = layout::machine(snap)?.context("das Backup enthält kein Datenträger-Layout (kein Image-Backup)")?;
        let sizes = layout::volume_sizes(snap);
        let (src, more) = system_and_more(&machine)?;
        let (mut src, more) = (src.with_sizes(&sizes), more.iter().map(|d| d.with_sizes(&sizes)).collect::<Vec<_>>());
        if snap.os == "windows" {
            adapt(&mut src, uefi());
        } else {
            same_start(&src, uefi())?;
        }
        let mut free = self.disks()?;
        let target = self.choose_disk(&free, src.required(), &src.serial)?;
        free.retain(|d| d.number != target.number);
        let all: Vec<_> = more.iter().map(names).collect();
        let mut pairs = vec![(src, target)];
        pairs.extend(self.choose_more(more, free)?);
        let mut jobs = vec![];
        for (source, disk) in &pairs {
            let plan = source.plan(disk.size)?;
            say!(rep, "Partitionsplan für Datenträger {} ({}):", disk.number, human(disk.size));
            drawing(&plan, disk.size).iter().for_each(|l| rep.log(l));
            jobs.push(Job { disk, source, plan });
        }
        let target = jobs[0].disk;
        os::check_rest(&jobs)?;
        self.check_source()?;
        if !self.auto {
            let total = snap.volumes.iter().map(|v| v.bytes).sum();
            let mut lines = vec![
                format!("Backup:  {} vom {when} ({})", snap.hostname, human(total)),
                format!("Ziel:    Datenträger {} · {} · {}", target.number, target.model, human(target.size)),
            ];
            let here = |j: &Job| {
                format!("Dazu:    {} → Datenträger {} · {} · {}", names(j.source), j.disk.number, j.disk.model, human(j.disk.size))
            };
            lines.extend(jobs[1..].iter().map(here));
            let there: Vec<_> = jobs[1..].iter().map(|j| names(j.source)).collect();
            lines.extend(all.iter().filter(|n| !there.contains(n)).map(|n| format!("Ohne:    {n}")));
            lines.extend([String::new(), "Neue Aufteilung:".into()]);
            lines.extend(drawing(&jobs[0].plan, target.size));
            let numbers: Vec<_> = jobs.iter().map(|j| j.disk.number.to_string()).collect();
            lines.extend([String::new(), format!("ALLE DATEN auf Datenträger {} werden gelöscht!", numbers.join(" und "))]);
            warn_outdated(self.ui);
            ensure!(self.ui.confirm("Wiederherstellung starten", &lines), "vom Benutzer abgebrochen");
        }
        let view = self.ui.progress(&format!("Wiederherstellung von {}", snap.hostname));
        jobs.iter().for_each(|j| self.wrote(j.disk));
        let numbers: Vec<_> = jobs.iter().map(|j| j.disk.number.to_string()).collect();
        step(rep, &view, 2.0, &format!("Partitioniere Datenträger {}", numbers.join(" und ")));
        let mut mounts = os::partition(&jobs, &snap.os).context("Partitionieren")?;
        self.volumes(&mounts, &view)?;
        step(rep, &view, 97.0, "Mache das System startfähig");
        os::make_bootable(&jobs[0], &mut mounts, rep, snap, &machine).context("Bootloader")?;
        self.mark_restored(&mounts, jobs[0].source);
        mounts.flush()
    }

    /// Füllt die leeren Platten der VM, in der das Rettungssystem läuft.
    fn guest(&mut self) -> Result<()> {
        let (order, rep) = (self.order, self.rep);
        let snap = &order.snap;
        os::supports(&snap.os)?;
        let machine = layout::machine(snap)?.context("Partitionslayout fehlt")?;
        let src = layout::image_disks(snap)?;
        ensure!((machine.firmware == "uefi") == uefi(), "falsche VM-Generation");
        let there = os::disks()?;
        let targets = match_disks(&src, &there)?;
        let mut jobs = vec![];
        for (source, disk) in src.iter().zip(targets) {
            os::check_empty(disk)?;
            jobs.push(Job { disk, source, plan: source.plan(disk.size)? });
        }
        self.check_source()?;
        let kind = &*order.ticket.hypervisor;
        let name = crate::target::hypervisor(kind);
        let view = self.ui.progress(&format!("Image als {name}-VM"));
        jobs.iter().for_each(|j| self.wrote(j.disk));
        step(rep, &view, 2.0, "Erstelle Partitionen auf den neuen virtuellen Festplatten");
        let mut mounts = os::partition(&jobs, &snap.os)?;
        self.volumes(&mounts, &view)?;
        step(rep, &view, 97.0, &format!("Bereite {name}-Treiber und Bootloader vor"));
        self.new_identity(&mounts, &src[0])?;
        os::prepare_guest(kind, &mounts, &src[0])?;
        os::make_bootable(&jobs[0], &mut mounts, rep, snap, &machine)?;
        self.mark_restored(&mounts, &src[0]);
        mounts.flush()
    }

    fn volumes(&mut self, mounts: &Mounts, view: &Progress) -> Result<()> {
        let (order, rep) = (self.order, self.rep);
        let mut vols: Vec<_> = order.snap.volumes.iter().collect();
        vols.sort_by_key(|v| v.key.len()); // `/` vor `/boot`
        let total = vols.iter().filter(|v| mounts.dirs.contains_key(&v.key)).map(|v| v.bytes).sum();
        let mut meter = Meter::new(self, view, total);
        let get = |id: &Id| order.source.get(id);
        let (mut done, mut files) = (0, 0);
        for v in vols {
            let Some(dir) = mounts.dirs.get(&v.key) else {
                ensure!(!order.ticket.image_vm, "Volume {} hat kein Ziel", v.key);
                say!(rep, "Volume {} wird nicht zurückgespielt", v.key);
                continue;
            };
            meter.step(done, &format!("Stelle {} wieder her ({})", v.key, human(v.bytes)));
            let mut target = mounts.sink(dir, &order.snap.os, v, rep)?;
            let st = restore::volume(&get, v, &mut *target, &[], &rep.cancel, &mut |st| {
                meter.show(&format!("{} · {} Dateien", v.key, st.files), files + st.files, done + st.bytes);
            })
            .with_context(|| v.key.clone())?;
            target.close().with_context(|| format!("{} abschließen", v.key))?;
            done += v.bytes;
            files += st.files;
            meter.step(done, &format!("{}: {} Dateien, {}", v.key, st.files, human(st.bytes)));
            if let Some(first) = st.named.first() {
                ensure!(!order.ticket.image_vm, "{}: {} Schreibfehler, erster Fehler: {first}", v.key, st.errors);
                say!(rep, "{}: {} Dateien konnten nicht geschrieben werden", v.key, st.errors);
                st.named.iter().take(100).for_each(|e| say!(rep, "  Fehler: {e}"));
            }
            self.record.items.push(v.key.clone());
            self.record.files += st.files;
            self.record.bytes += st.bytes;
        }
        Ok(())
    }

    /// Gibt dem Agent in der neuen VM eine eigene Identität. Mit der alten
    /// träte er als der Rechner auf, der weiter läuft. Klappt es nicht, hat
    /// die VM keinen Agent, bis er dort neu eingerichtet wird.
    fn new_identity(&mut self, mounts: &Mounts, d: &layout::Disk) -> Result<()> {
        #[derive(Deserialize)]
        struct Identity {
            agent_id: String,
            secret: String,
        }
        let Some(file) = mounts.agent_dir(d).map(|d| d.join("agent.json")).filter(|f| f.exists()) else {
            self.record.agentless = true;
            return Ok(());
        };
        let change = || -> Result<String> {
            let Source::Server(c) = &self.order.source else { bail!("kein Server") };
            let mut cfg: Value = serde_json::from_slice(&fs::read(&file)?)?;
            let path = format!("/api/agent/jobs/{}/identity", self.order.ticket.job_id);
            let id: Identity = c.post(&path, &json!({}), Duration::from_secs(60))?.context("leere Antwort")?;
            ensure!(!id.agent_id.is_empty() && !id.secret.is_empty(), "Antwort ohne Kennung");
            cfg["agent_id"] = json!(id.agent_id);
            cfg["secret"] = json!(id.secret);
            os::write_private(&file, &serde_json::to_vec_pretty(&cfg)?)?;
            Ok(id.agent_id)
        };
        match change() {
            Ok(id) => say!(self.rep, "Agent der VM als eigener Agent {id} angemeldet"),
            Err(e) => {
                say!(self.rep, "Keine eigene Agent-Identität für die VM ({e:#}): Agent-Konfiguration entfernt");
                fs::remove_file(&file)?;
            }
        }
        Ok(())
    }

    /// Notiz für den Agent im neuen System: Beim ersten Start meldet er damit,
    /// auf welcher Hardware er jetzt läuft.
    fn mark_restored(&self, mounts: &Mounts, d: &layout::Disk) {
        let Some(dir) = mounts.agent_dir(d).filter(|d| d.join("agent.json").exists()) else { return };
        if matches!(self.order.source, Source::File { .. }) {
            return; // Davon weiß kein Server
        }
        let now = clock::now().timestamp().as_second();
        let note = json!({"job_id": self.order.ticket.job_id, "snapshot_id": self.order.snap.id, "time": now});
        if let Err(e) = os::write_private(&dir.join("restored.json"), note.to_string().as_bytes()) {
            say!(self.rep, "Hinweis für den Agent nicht geschrieben: {e:#}");
        }
    }

    /// Nachweis: womit, worauf und was.
    fn outcome(&self, r: &Result<()>, message: String) -> Outcome {
        if r.is_err() {
            return Outcome { message, ..Outcome::default() };
        }
        let (x, mut hw) = (&self.record, hardware::collect());
        hw.disks.clone_from(&x.disks);
        let target = x.disks.iter().map(|d| &*d.name).collect::<Vec<_>>().join(", ");
        let mut report = json!({"software": format!("Bastion-Rettungssystem {VERSION}"), "environment": hardware::environment(),
            "target": target, "items": x.items, "files": x.files, "bytes": x.bytes, "hardware": hw});
        if x.agentless {
            report["agentless"] = json!(true);
        }
        if let Some(s) = &x.source {
            report["source"] = s.clone();
        }
        Outcome { report: Some(report), ..Outcome::ok(message) }
    }
}

/// Spielt zurück und meldet dem Server dabei den Stand.
fn work(s: &mut Session) -> Result<()> {
    let rep = s.rep;
    let Source::Server(c) = &s.order.source else { return s.restore() };
    let path = |what: &str| format!("/api/agent/jobs/{}/{what}", rep.job);
    let r = thread::scope(|t| {
        let (stop, stopped) = bounded::<()>(0);
        t.spawn(move || {
            while stopped.recv_timeout(Duration::from_secs(3)).is_err_and(|e| e.is_timeout()) {
                if let Ok(Some(w)) = c.post::<Wish>(&path("progress"), &rep.take(), Duration::from_secs(15)) {
                    rep.obey(&w);
                }
            }
        });
        let r = s.restore();
        drop(stop);
        r
    });
    let guest = s.order.ticket.image_vm;
    let message = match &r {
        Err(e) if guest => format!("{e:#}"),
        Err(e) if s.record.disks.is_empty() => {
            format!("Wiederherstellung fehlgeschlagen: {e:#}. Die Festplatte wurde nicht verändert")
        }
        Err(e) => format!("Wiederherstellung fehlgeschlagen: {e:#}"),
        Ok(()) if guest => "Systemabbild geschrieben".into(),
        Ok(()) => {
            let what = if s.order.snap.kind == "vm" { "VM" } else { "Image" };
            format!("{what} erfolgreich wiederhergestellt ({})", span(s.begun.elapsed()))
        }
    };
    rep.log(&message);
    let mut out = s.outcome(&r, message);
    out.log = rep.take().log;
    for n in 0..5 {
        sleep(Duration::from_secs(n));
        match c.tell(&path("result"), &out, Duration::from_secs(60)) {
            Ok(()) => break,
            Err(e) => say!(rep, "Ergebnis nicht übermittelt: {e:#}"),
        }
    }
    r
}

/// `auto`: Der Auftrag liegt auf der Platte dieses Rechners, niemand sitzt
/// davor.
pub fn run(auto: bool) -> Result<()> {
    let ui = Ui::open();
    let shown = ui.clone();
    let log = Log::to(move |t| shown.log(t));
    ui.set_keyboard(false);
    let r = session(&ui, &log, auto);
    ui.close();
    match r {
        Ok(End::Reboot) => os::reboot(),
        Ok(End::PowerOff) => os::power_off(),
        Ok(End::Leave) => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

enum End {
    Reboot,
    PowerOff,
    /// Zurück zur Eingabeaufforderung.
    Leave,
}

fn session(ui: &Ui, log: &Log, auto: bool) -> Result<End> {
    let rep = Report::new(0, log.clone());
    say!(rep, "Bastion Rettungssystem {VERSION}");
    os::prepare();
    if cards().is_empty() {
        os::network_drivers(&rep);
    }
    let found = os::find_ticket();
    let guest = found.as_ref().is_some_and(|t| t.image_vm);
    let auto = auto && found.is_some() || guest;
    let order = match found {
        Some(t) => {
            ui.set_server(Server::new(&t.server, &t.fingerprint));
            if auto {
                menu::saved_network(ui, &rep, &t.network);
            }
            let order = menu::connect(ui, &rep, t)?;
            if order.is_some() {
                renew(ui, &rep, &ui.server());
            }
            order
        }
        None => match menu::choose(ui, &rep) {
            menu::Choice::Order(o) => Some(*o),
            menu::Choice::Reboot => return Ok(End::Reboot),
            menu::Choice::Leave => return Ok(End::Leave),
        },
    };
    let Some(order) = order else {
        return Ok(if guest { End::PowerOff } else { End::Reboot });
    };
    let rep = Report::new(order.ticket.job_id, log.clone());
    let mut s = Session { ui, rep: &rep, order: &order, auto, begun: Instant::now(), record: Record::default() };
    let r = work(&mut s);
    if guest {
        return Ok(End::PowerOff);
    }
    let line = |l: &[&str]| l.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
    if let Err(e) = r {
        let e = format!("{e:#}");
        if !s.record.disks.is_empty() {
            let hint =
                ["Die Festplatte ist unvollständig. Bitte den Auftrag erneut starten", "(Weboberfläche oder dieses Rettungsmedium)."];
            ui.message("Wiederherstellung fehlgeschlagen", &line(&[&e, "", hint[0], hint[1]]), true, None);
            return if auto { Ok(End::Reboot) } else { Err(anyhow!(e)) };
        }
        let mut lines = line(&[&e, "", "Die Festplatte wurde nicht verändert."]);
        if auto {
            lines.push("Neustart in das bisherige System in 30 Sekunden.".into());
        }
        ui.message("Wiederherstellung abgebrochen", &lines, true, auto.then_some(Duration::from_secs(30)));
        return if auto { Ok(End::Reboot) } else { Err(anyhow!(e)) };
    }
    let name = if order.snap.kind == "vm" { format!("VM {}", order.volume) } else { order.snap.hostname.clone() };
    let mut lines = vec![format!("{name} ist wiederhergestellt (Dauer {}).", span(s.begun.elapsed())), String::new()];
    if auto {
        lines.push("Neustart in 15 Sekunden …".into());
    } else {
        let tip = [
            "Tipp: Ist der Rechner ein Klon eines laufenden Systems,",
            "vor dem Neustart die Netzwerkverbindung trennen (gleiche IP/Name).",
            "",
        ];
        lines.extend(line(&tip));
        lines.push("Taste drücken für Neustart.".into());
    }
    ui.message("Fertig", &lines, false, auto.then_some(Duration::from_secs(15)));
    Ok(End::Reboot)
}

/// Zuordnung der Dateien einer VM-Sicherung zu ihren Platten.
type Files<T> = HashMap<String, T>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching() {
        let src = |n: i64| layout::Disk { size: n, ..layout::Disk::default() };
        let there = |sizes: &[i64]| -> Vec<_> {
            sizes.iter().enumerate().map(|(number, size)| Disk { number, size: *size, ..Disk::default() }).collect()
        };
        let (a, b) = (there(&[10, 20, 30]), there(&[10, 10]));
        let m = match_disks(&[src(30), src(10)], &a).unwrap();
        assert_eq!((m[0].number, m[1].number), (2, 0));
        assert!(match_disks(&[src(10)], &b).is_err() && match_disks(&[src(40)], &a).is_err());
        assert!(match_disks(&[src(10), src(10)], &a).is_err());
    }

    #[test]
    fn other_firmware() {
        let p = |role: &str| Partition { role: role.into(), ..Partition::default() };
        let roles = |d: &layout::Disk| d.partitions.iter().map(|p| p.role.clone()).collect::<Vec<_>>();
        let mut d = layout::Disk { style: "mbr".into(), partitions: vec![p("boot"), p("system")], ..layout::Disk::default() };
        adapt(&mut d, true);
        assert_eq!((&*d.style, roles(&d)), ("gpt", vec!["esp".into(), "msr".into(), "system".into()]));
        adapt(&mut d, true);
        assert_eq!(d.partitions.len(), 3);
        adapt(&mut d, false);
        assert_eq!((&*d.style, roles(&d)), ("mbr", vec!["system".to_owned()]));
    }

    #[test]
    fn linux_keeps_its_firmware() {
        let disk = |style: &str, roles: &[&str]| layout::Disk {
            style: style.into(),
            partitions: roles.iter().map(|r| Partition { role: (*r).into(), ..Partition::default() }).collect(),
            ..layout::Disk::default()
        };
        let (bios, efi, both) = (disk("mbr", &["boot", "lvm"]), disk("gpt", &["esp", "lvm"]), disk("gpt", &["biosboot", "esp", "lvm"]));
        assert!(same_start(&bios, false).is_ok() && same_start(&efi, true).is_ok());
        assert!(same_start(&both, false).is_ok() && same_start(&both, true).is_ok());
        assert!(same_start(&bios, true).is_err_and(|e| e.to_string().contains("nur mit BIOS")));
        assert!(same_start(&efi, false).is_err_and(|e| e.to_string().contains("nur mit UEFI")));
    }

    #[test]
    fn times() {
        let t = [5, 65, 3725].map(|s| span(Duration::from_secs(s)));
        assert_eq!(t, ["5 s", "1 min 5 s", "1 h 2 min"]);
    }

    #[test]
    fn gauges_stay_in_place() {
        let all = [(0, 0, 0, 0.0), (5, 57 << 30, 1, 0.1), ((1023 << 20) + 943_718, 1 << 40, 9_999_999, 1_073_636_966.0)];
        for (done, total, files, rate) in all {
            let [a, b] = gauges("Gesichert", done, total, files, rate, Instant::now());
            let at = |l: &str, word: &str| l.chars().count() - l[l.find(word).unwrap()..].chars().count();
            assert_eq!([&a, &b].map(|l| l.chars().count()), [64, 64], "{a}\n{b}");
            assert_eq!([at(&a, "Gesamt"), at(&b, "Restzeit"), at(&a, "Dateien"), at(&b, "Laufzeit")], [24, 24, 45, 45], "{a}\n{b}");
        }
    }

    #[test]
    fn data_disks() {
        const GIB: i64 = 1 << 30;
        let data = |v: &str, size: i64| json!({"role": "data", "volume": v, "size": size, "used": GIB});
        let m: Machine = serde_json::from_value(json!({"disks": [
            {"number": 0, "style": "mbr", "partitions": [data("D:", 3 * GIB), data("E:", 3 * GIB)]},
            {"number": 1, "partitions": [{"role": "system", "volume": "C:", "size": 9 * GIB}]},
            {"number": 2, "partitions": [data("", GIB)]}]}))
        .unwrap();
        let (system, more) = system_and_more(&m).unwrap();
        assert_eq!((system.number, more.len(), &*names(more[0])), (1, 1, "D:, E:"));
        let mut d = more[0].clone();
        fit_table(&mut d, 8 * GIB).unwrap();
        assert_eq!(d.style, "mbr");
        fit_table(&mut d, 2 << 40).unwrap();
        assert_eq!(d.style, "gpt");
        (d.style, d.partitions) = ("mbr".into(), vec![d.partitions[0].clone(); 5]);
        fit_table(&mut d, 20 * GIB).unwrap();
        assert_eq!(d.style, "gpt");
    }
}
