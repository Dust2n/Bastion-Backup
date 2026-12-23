//! Hält eine VM an einem Zeitpunkt fest und liest ihre Platten.
//!
//! Der Host gibt die Platten einer laufenden VM nicht heraus. Eine VM, die
//! aus ist, exportiert er dagegen. Darum bekommt eine Hilfs-VM ohne Netz die
//! eingefrorenen Platten und wird exportiert, ohne etwas zu kopieren. Sie
//! wird danach nur abgemeldet: Löschen nähme die Platten des Originals mit.
//! Geht das nicht, kopiert der Host die Platten. Die Platten einer VM, die
//! aus ist, kommen direkt vom Datastore.

use super::soap::{Node, Obj, Session, esc};
use super::stream::{Body, Direct, Export};
use super::{HELPER, Props, capacity, find, text, vm_of};
use crate::report::Report;
use crate::say;
use crate::upload::Cancel;
use crate::vm::{Checkpoint, DiskReader, Vm, VmDisk};
use anyhow::{Context, Result, anyhow, bail, ensure};
use crossbeam_channel::{RecvTimeoutError, Sender, bounded};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

/// Name der Snapshots und Kopien.
const PREFIX: &str = "bastion-";
/// Ordner für Kopien auf jedem Datastore.
const TMP: &str = "bastion-tmp";

struct Disk {
    store: Obj,
    /// `[Datastore] vm/vm.vmdk`, durch den Snapshot eingefroren
    src: String,
    copy: Option<String>,
    key: i64,
    size: u64,
    tracked: bool,
    areas: Option<Vec<(u64, u64)>>,
}

struct Lease {
    lease: Obj,
    /// Platte → Adresse
    urls: HashMap<String, String>,
    received: Arc<AtomicU64>,
    _alive: Sender<()>,
}

pub struct Frozen {
    s: Arc<Session>,
    vm: Obj,
    center: Obj,
    /// Pfad des Rechenzentrums für Adressen von Dateien
    center_path: String,
    tag: String,
    snap: Option<Obj>,
    disks: Vec<VmDisk>,
    files: HashMap<String, Disk>,
    how: &'static str,
    helper: Option<(Obj, String)>,
    lease: Option<Lease>,
    released: bool,
}

/// Zerlegt `[Datastore] pfad`.
fn split(path: &str) -> Option<(&str, &str)> {
    path.strip_prefix('[')?.split_once(']').map(|(d, p)| (d, p.trim_start()))
}

/// Dateien, in die eine VM nach einem Snapshot schreibt: `vm-000001.vmdk`.
fn is_delta(path: &str) -> bool {
    let n = path.strip_suffix(".vmdk").and_then(|p| p.rsplit_once('-')).map_or("", |(_, n)| n);
    n.len() == 6 && n.bytes().all(|b| b.is_ascii_digit())
}

/// Ordner einer Hilfs-VM. Leer, wenn es keiner ist: Dann wird nichts gelöscht.
fn helper_dir(vmx: &str) -> String {
    let dir = vmx.rsplit_once('/').map_or("", |(d, _)| d);
    let ours = split(dir).is_some_and(|(_, p)| p.starts_with(HELPER) && !p.contains('/'));
    if ours { dir.into() } else { String::new() }
}

fn encode(s: &str) -> String {
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"-._~/".contains(&b);
    s.bytes().fold(String::new(), |o, b| if keep(b) { o + &char::from(b).to_string() } else { o + &format!("%{b:02X}") })
}

fn stamp() -> String {
    jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S").to_string()
}

fn snapshots<'a>(list: impl Iterator<Item = &'a Node>, out: &mut Vec<(&'a str, Obj)>) {
    for t in list {
        snapshots(t.all("childSnapshotList"), out);
        out.push((t.text("name"), t.get("snapshot").map(Node::obj).unwrap_or_default()));
    }
}

/// Angaben zu einer Platte des Exports: Anschluss am Ende des Schlüssels,
/// `/vm-2/VirtualLsiLogicSASController0:1`.
fn unit_of(key: &str) -> Option<(usize, usize)> {
    let (a, b) = key.rsplit_once(':')?;
    let digits = a.len() - a.bytes().rev().take_while(u8::is_ascii_digit).count();
    Some((a[digits..].parse().ok()?, b.parse().ok()?))
}

/// Bus und Platz der `i`-ten Platte. Platz 7 gehört dem Controller.
fn place(i: usize) -> (usize, usize) {
    (i / 15, i % 15 + usize::from(i % 15 >= 7))
}

impl Frozen {
    /// Hält die VM fest. Bei einem Fehler bleibt nichts auf dem Host zurück.
    pub fn new(s: Arc<Session>, vm: &Vm, rep: &Report) -> Result<Self> {
        let tag = vm.id.replace('-', "").chars().take(12).collect();
        let mut f = Self {
            s,
            vm: Obj::default(),
            center: Obj::default(),
            center_path: String::new(),
            tag,
            snap: None,
            disks: vec![],
            files: HashMap::new(),
            how: "offline",
            helper: None,
            lease: None,
            released: false,
        };
        if let Err(e) = f.freeze(vm, rep) {
            if let Err(r) = f.release() {
                say!(rep, "VM {}: {r:#}", vm.name);
            }
            return Err(e);
        }
        Ok(f)
    }

    fn freeze(&mut self, vm: &Vm, rep: &Report) -> Result<()> {
        let s = self.s.clone();
        let name = &vm.name;
        let (obj, mut p) = find(&s, vm)?;
        self.vm = obj;
        self.find_center()?;
        self.remove_old_helpers(rep); // sie nutzen Platten alter Snapshots
        if self.remove_old_snapshots(&p, rep) {
            p = find(&s, vm)?.1;
        }
        let mut own = vec![];
        snapshots(p.get("snapshot").iter().flat_map(|n| n.all("rootSnapshotList")), &mut own);
        if !own.is_empty() {
            let names: Vec<_> = own.iter().rev().map(|(n, _)| *n).collect();
            bail!("die VM hat eigene Snapshots ({}): vor der Sicherung löschen, damit Bastion die Platten lesen kann", names.join(", "));
        }
        // Damit nennt der Host die belegten Bereiche. Es wirkt ab dem nächsten Snapshot.
        if p.get("config").is_none_or(|c| c.text("changeTrackingEnabled") != "true") {
            let spec = "<spec><changeTrackingEnabled>true</changeTrackingEnabled></spec>";
            match s.task(&self.vm, "ReconfigVM_Task", spec, &rep.cancel, |_| ()) {
                Ok(_) => say!(rep, "VM {name}: Changed Block Tracking eingeschaltet (liest künftig nur belegte Bereiche)"),
                Err(e) => say!(rep, "VM {name}: Changed Block Tracking nicht eingeschaltet ({e:#}), die Platten werden ganz gelesen"),
            }
        }

        let running = text(&p, "runtime.powerState") == "poweredOn";
        if running {
            self.how = "crash";
            if text(&p, "guest.toolsRunningStatus") == "guestToolsRunning" {
                match self.snapshot(true, &rep.cancel) {
                    Ok(o) => (self.snap, self.how) = (Some(o), "application"),
                    Err(e) => say!(rep, "VM {name}: Snapshot mit Stilllegung im Gast fehlgeschlagen ({e:#}), versuche ohne"),
                }
            } else {
                say!(rep, "VM {name}: VMware Tools laufen nicht, der Snapshot ist nur absturzkonsistent");
            }
        }
        let snap = match self.snap.clone() {
            Some(s) => s,
            None => self.snapshot(false, &rep.cancel).context("Snapshot")?,
        };
        self.snap = Some(snap.clone());

        // Die Platten, wie sie beim Snapshot waren
        let config = s.props(&snap, &["config"])?.remove("config").context("Snapshot ohne Angaben")?;
        self.disks = vm_of(name, &config, "").0.disks;
        ensure!(!self.disks.is_empty(), "die VM hat keine sicherbare Festplatte");
        for d in config.get("hardware").iter().flat_map(|h| h.all("device")).filter(|d| d.class == "VirtualDisk") {
            let (Some(b), src) = (d.get("backing"), d.text("backing.fileName")) else { continue };
            let Some(store) = b.get("datastore").filter(|_| b.class == "VirtualDiskFlatVer2BackingInfo" && src.ends_with(".vmdk")) else {
                continue;
            };
            let disk = Disk {
                store: Obj::new("Datastore", &store.text),
                src: src.into(),
                copy: None,
                key: d.num("key"),
                size: capacity(d) as u64,
                tracked: !b.text("changeId").is_empty(),
                areas: None,
            };
            self.files.insert(src.into(), disk);
        }
        if let Some(d) = self.disks.iter().find(|d| !self.files.contains_key(&d.path)) {
            bail!("Platte {}: Art nicht unterstützt (nur VMFS-/NFS-Platten ohne eigene Snapshots)", d.path);
        }
        self.remove_old_copies(rep);
        if running {
            match self.export(vm, &p, &rep.cancel) {
                Ok(()) => {
                    say!(rep, "VM {name}: lese die Platten über die Hilfs-VM {HELPER}{} (ohne Kopie)", self.tag);
                    return Ok(());
                }
                Err(e) if rep.cancel.is_set() => return Err(e),
                Err(e) => say!(rep, "VM {name}: Lesen über eine Hilfs-VM nicht möglich ({e:#}), kopiere die Platten stattdessen"),
            }
            if let Err(e) = self.end_export() {
                say!(rep, "VM {name}: {e:#}");
            }
        }
        self.direct_or_copy(name, !running && !self.disks.iter().any(|d| is_delta(&d.path)), rep)
    }

    /// Eine VM, die aus ist, sperrt ihre Platten nicht. Der Snapshot hält sie
    /// nur fest, falls sie inzwischen startet.
    fn direct_or_copy(&mut self, name: &str, direct: bool, rep: &Report) -> Result<()> {
        let stamp = stamp();
        for (i, path) in self.disks.iter().map(|d| d.path.clone()).enumerate() {
            let areas = self.areas(&self.files[&path], rep);
            let f = &self.files[&path];
            let used = areas.as_ref().map_or(f.size, |a| a.iter().map(|(from, to)| to - from).sum()) as i64;
            if direct {
                say!(rep, "VM {name} ist aus: lese {path} direkt ({} MiB belegt)", used >> 20);
                self.files.entry(path).and_modify(|f| f.areas = areas);
                continue;
            }
            let store = split(&path).map_or("", |(d, _)| d);
            self.check_space(&f.store, store, used)?;
            let copy = format!("[{store}] {TMP}/{PREFIX}{}-{stamp}-{i}.vmdk", self.tag);
            say!(rep, "VM {name}: kopiere {path} ({} MiB belegt) für das Lesen", used >> 20);
            self.files.entry(path.clone()).and_modify(|f| (f.areas, f.copy) = (areas, Some(copy.clone())));
            self.copy(&path, &copy, store, rep).with_context(|| format!("Platte {path} kopieren"))?;
        }
        if !direct {
            // Gelesen wird die Kopie, die VM läuft gleich ohne Snapshot weiter
            if let Err(e) = self.remove_snapshot() {
                say!(rep, "VM {name}: Snapshot nicht gelöscht ({e:#}), wird beim nächsten Backup entfernt");
                self.snap = None;
            }
        }
        Ok(())
    }

    /// Sucht das Rechenzentrum, in dem die VM liegt.
    fn find_center(&mut self) -> Result<()> {
        let (mut at, mut path) = (self.vm.clone(), vec![]);
        for _ in 0..30 {
            let p = self.s.props(&at, &["parent", "name"])?;
            if at.kind == "Datacenter" {
                self.center = at.clone();
            }
            let Some(up) = p.get("parent").map(Node::obj).filter(|o| !o.id.is_empty()) else { break };
            if !self.center.id.is_empty() {
                path.insert(0, text(&p, "name").replace("%2f", "/").replace("%25", "%"));
            }
            at = up;
        }
        self.center_path = path.join("/");
        ensure!(!self.center.id.is_empty(), "Rechenzentrum der VM nicht gefunden");
        Ok(())
    }

    fn snapshot(&self, quiesce: bool, cancel: &Cancel) -> Result<Obj> {
        let args = format!(
            "<name>{PREFIX}{}</name><description>Bastion Backup (wird nach dem Lesen gelöscht)</description><memory>false</memory><quiesce>{quiesce}</quiesce>",
            stamp()
        );
        cancel.check()?;
        // Nicht abbrechen: Sonst bliebe ein Snapshot zurück, von dem niemand weiß
        let r = self.s.task(&self.vm, "CreateSnapshot_Task", &args, &Cancel::default(), |_| ())?;
        ensure!(!r.text.is_empty(), "Host nennt keinen Snapshot");
        Ok(Obj::new("VirtualMachineSnapshot", &r.text))
    }

    fn remove(&self, snap: &Obj) -> Result<()> {
        let args = "<removeChildren>false</removeChildren><consolidate>true</consolidate>";
        self.s.task(snap, "RemoveSnapshot_Task", args, &Cancel::default(), |_| ())?;
        // Hat der Host eine gerade gelesene Platte noch offen, bleibt die VM
        // sonst an der Änderungsdatei hängen, und die wächst weiter
        for n in 1..=6 {
            let p = self.s.props(&self.vm, &["runtime.consolidationNeeded"])?;
            if text(&p, "runtime.consolidationNeeded") != "true" {
                return Ok(());
            }
            thread::sleep(Duration::from_secs(n));
            let _ = self.s.task(&self.vm, "ConsolidateVMDisks_Task", "", &Cancel::default(), |_| ());
        }
        bail!("der Host hat die Änderungen seit dem Snapshot noch nicht zurückgeschrieben")
    }

    fn remove_snapshot(&mut self) -> Result<()> {
        if let Some(s) = &self.snap {
            self.remove(s)?;
            self.snap = None;
        }
        Ok(())
    }

    fn remove_old_snapshots(&self, p: &Props, rep: &Report) -> bool {
        let mut all = vec![];
        snapshots(p.get("snapshot").iter().flat_map(|n| n.all("rootSnapshotList")), &mut all);
        all.retain(|(n, _)| n.starts_with(PREFIX));
        for (n, o) in &all {
            match self.remove(o) {
                Ok(()) => say!(rep, "Alten Snapshot {n} eines abgebrochenen Backups gelöscht"),
                Err(e) => say!(rep, "Alter Snapshot {n} nicht gelöscht: {e:#}"),
            }
        }
        !all.is_empty()
    }

    /// Belegte Bereiche beim Snapshot. `None`: unbekannt.
    fn areas(&self, f: &Disk, rep: &Report) -> Option<Vec<(u64, u64)>> {
        let snap = self.snap.as_ref().filter(|_| f.tracked)?;
        let (mut out, mut at) = (vec![], 0);
        while at < f.size {
            let args =
                format!("{}<deviceKey>{}</deviceKey><startOffset>{at}</startOffset><changeId>*</changeId>", snap.xml("snapshot"), f.key);
            let r = self.s.call(&self.vm, "QueryChangedDiskAreas", &args);
            let r = r.inspect_err(|e| say!(rep, "Belegte Bereiche nicht abfragbar ({e:#}), lese die ganze Platte")).ok()?;
            let r = r.get("returnval")?;
            out.extend(r.all("changedArea").map(|a| {
                let from = a.num("start").max(0) as u64;
                (from, (from + a.num("length").max(0) as u64).min(f.size))
            }));
            let next = (r.num("startOffset") + r.num("length")).max(0) as u64;
            if next <= at {
                break;
            }
            at = next;
        }
        out.sort_unstable();
        Some(out)
    }

    fn check_space(&self, store: &Obj, name: &str, need: i64) -> Result<()> {
        let Ok(p) = self.s.props(store, &["summary"]) else { return Ok(()) };
        let Some(sum) = p.get("summary") else { return Ok(()) };
        let free = sum.num("freeSpace");
        ensure!(
            free - need >= sum.num("capacity") / 20,
            "auf dem Datastore {name} ist zu wenig Platz für die Kopie zum Lesen ({} GiB frei, {} GiB nötig plus Reserve)",
            free >> 30,
            need >> 30
        );
        Ok(())
    }

    fn copy(&self, from: &str, to: &str, store: &str, rep: &Report) -> Result<()> {
        let dir = format!(
            "<name>{}</name>{}<createParentDirectories>true</createParentDirectories>",
            esc(&format!("[{store}] {TMP}")),
            self.center.xml("datacenter")
        );
        let _ = self.s.call(&self.s.files, "MakeDirectory", &dir); // gibt es meist schon
        let args = format!(
            "<sourceName>{}</sourceName>{}<destName>{}</destName>{}<destSpec xsi:type=\"FileBackedVirtualDiskSpec\"><diskType>thin</diskType>\
             <adapterType>lsiLogic</adapterType><capacityKb>0</capacityKb></destSpec><force>false</force>",
            esc(from),
            self.center.xml("sourceDatacenter"),
            esc(to),
            self.center.xml("destDatacenter")
        );
        let begun = Instant::now();
        let mut last = begun;
        let tell = |pct| {
            if last.elapsed() > Duration::from_secs(60) {
                last = Instant::now();
                say!(rep, "… {pct} % kopiert ({} s)", begun.elapsed().as_secs());
            }
        };
        self.s.task(&self.s.disks, "CopyVirtualDisk_Task", &args, &rep.cancel, tell).map(drop)
    }

    fn delete_disk(&self, path: &str) -> Result<()> {
        let args = format!("<name>{}</name>{}", esc(path), self.center.xml("datacenter"));
        self.s.task(&self.s.disks, "DeleteVirtualDisk_Task", &args, &Cancel::default(), |_| ()).map(drop)
    }

    fn remove_old_copies(&self, rep: &Report) {
        let mut done = HashSet::new();
        for f in self.files.values() {
            let Some((store, _)) = split(&f.src).filter(|_| done.insert(&f.store)) else { continue };
            let Some(browser) = self.s.props(&f.store, &["browser"]).ok().and_then(|mut p| p.remove("browser")) else { continue };
            let args = format!(
                "<datastorePath>{}</datastorePath><searchSpec><matchPattern>{PREFIX}{}-*.vmdk</matchPattern></searchSpec>",
                esc(&format!("[{store}] {TMP}")),
                esc(&self.tag)
            );
            // Ohne den Ordner scheitert die Suche
            let Ok(r) = self.s.task(&browser.obj(), "SearchDatastore_Task", &args, &rep.cancel, |_| ()) else { continue };
            let names = r.all("file").map(|f| f.text("path")).filter(|n| !n.ends_with("-flat.vmdk") && !n.ends_with("-ctk.vmdk"));
            for n in names {
                if self.delete_disk(&format!("[{store}] {TMP}/{n}")).is_ok() {
                    say!(rep, "Alte Kopie {n} eines abgebrochenen Backups gelöscht");
                }
            }
        }
    }

    /// Meldet eine Hilfs-VM mit den eingefrorenen Platten an und startet
    /// ihren Export.
    fn export(&mut self, vm: &Vm, p: &Props, cancel: &Cancel) -> Result<()> {
        let (folder, pool) = (p.get("parent").map(Node::obj), p.get("resourcePool").map(Node::obj));
        let (folder, pool) = folder.zip(pool).context("Ressourcenpool oder Ordner der VM unbekannt")?;
        ensure!(self.disks.len() <= 60, "zu viele Platten für eine Hilfs-VM");
        let mut devices = String::new();
        let mut add = |device: String| devices += &format!("<deviceChange><operation>add</operation>{device}</deviceChange>");
        for (i, d) in self.disks.iter().enumerate() {
            let (bus, unit) = place(i);
            if unit == 0 {
                add(format!(
                    "<device xsi:type=\"VirtualLsiLogicSASController\"><key>{}</key><busNumber>{bus}</busNumber><sharedBus>noSharing</sharedBus></device>",
                    1000 + bus
                ));
            }
            let f = &self.files[&d.path];
            add(format!(
                "<device xsi:type=\"VirtualDisk\"><key>{}</key><backing xsi:type=\"VirtualDiskFlatVer2BackingInfo\"><fileName>{}</fileName>\
                 <diskMode>persistent</diskMode></backing><controllerKey>{}</controllerKey><unitNumber>{unit}</unitNumber>\
                 <capacityInKB>{}</capacityInKB><capacityInBytes>{}</capacityInBytes></device>",
                2000 + i,
                esc(&f.src),
                1000 + bus,
                f.size >> 10,
                f.size
            ));
        }
        let store = split(&self.disks[0].path).map_or("", |(d, _)| d);
        let note = format!("Bastion Backup: Hilfs-VM zum Lesen von {}. Wird nach dem Backup entfernt. Nicht starten.", vm.name);
        let args = format!(
            "<config><name>{HELPER}{}</name><guestId>otherGuest64</guestId><annotation>{}</annotation><files><vmPathName>{}</vmPathName></files>\
             <numCPUs>1</numCPUs><memoryMB>16</memoryMB>{devices}</config>{}",
            esc(&self.tag),
            esc(&note),
            esc(&format!("[{store}]")),
            pool.xml("pool")
        );
        cancel.check()?;
        let r = self.s.task(&folder, "CreateVM_Task", &args, &Cancel::default(), |_| ()).context("Hilfs-VM anlegen")?;
        let helper = Obj::new("VirtualMachine", &r.text);
        self.helper = Some((helper.clone(), String::new()));
        let p = self.s.props(&helper, &["config.files.vmPathName"])?;
        self.helper = Some((helper.clone(), helper_dir(text(&p, "config.files.vmPathName"))));

        let lease = self.s.call(&helper, "ExportVm", "").context("Export starten")?;
        let lease = lease.get("returnval").context("Export ohne Antwort")?.obj();
        let (stop, stopped) = bounded(0);
        let received = Arc::new(AtomicU64::new(0));
        self.lease = Some(Lease { lease: lease.clone(), urls: HashMap::new(), received: received.clone(), _alive: stop });
        let info = loop {
            let mut p = self.s.props(&lease, &["state", "info", "error"])?;
            match text(&p, "state") {
                "ready" => break p.remove("info").context("Export ohne Angaben")?,
                "error" => bail!("Export: {}", p.get("error").map_or("", |e| e.text("localizedMessage"))),
                _ => cancel.sleep(Duration::from_millis(500))?,
            }
        };
        // Ohne Lebenszeichen beendet der Host den Export nach einigen Minuten
        let (s, total) = (self.s.clone(), (info.num("totalDiskCapacityInKB") as u64 * 1024).max(1));
        thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_secs(10)) {
                let pct = (received.load(Relaxed) * 100 / total).min(99);
                let _ = s.call(&lease, "HttpNfcLeaseProgress", &format!("<percent>{pct}</percent>"));
            }
        });
        let is_disk = |d: &&Node| d.text("disk") == "true" || d.text("url").ends_with(".vmdk");
        let items: Vec<_> = info.all("deviceUrl").filter(is_disk).collect();
        ensure!(items.len() == self.disks.len(), "Export liefert {} von {} Platten", items.len(), self.disks.len());
        let named = |i| items.iter().find(|d| unit_of(d.text("importKey")).or_else(|| unit_of(d.text("key"))) == Some(place(i)));
        let sure = (0..items.len()).all(|i| named(i).is_some());
        let urls = self.disks.iter().enumerate().map(|(i, d)| {
            let item = if sure { named(i).unwrap_or(&items[i]) } else { &items[i] };
            // Der Host nennt sich selbst „*“
            (d.path.clone(), item.text("url").replacen("https://*", &self.s.url(""), 1))
        });
        let urls = urls.collect();
        self.lease.as_mut().context("Export beendet")?.urls = urls;
        Ok(())
    }

    fn end_export(&mut self) -> Result<()> {
        if let Some(l) = self.lease.take() {
            if self.s.call(&l.lease, "HttpNfcLeaseComplete", "").is_err() {
                let _ = self.s.call(&l.lease, "HttpNfcLeaseAbort", "");
            }
        }
        self.helper.take().map_or(Ok(()), |(vm, dir)| self.remove_helper(&vm, &dir))
    }

    /// Meldet eine Hilfs-VM ab und löscht ihren Ordner.
    fn remove_helper(&self, vm: &Obj, dir: &str) -> Result<()> {
        let mut n = 0;
        while let Err(e) = self.s.call(vm, "UnregisterVM", "") {
            // Kurz nach dem Export lehnt der Host noch ab
            n += 1;
            ensure!(n < 24, "Hilfs-VM abmelden: {e:#}");
            thread::sleep(Duration::from_secs(5));
        }
        if dir.is_empty() {
            return Ok(());
        }
        let args = format!("<name>{}</name>{}", esc(dir), self.center.xml("datacenter"));
        let r = self.s.task(&self.s.files, "DeleteDatastoreFile_Task", &args, &Cancel::default(), |_| ());
        r.map(drop).with_context(|| format!("Ordner der Hilfs-VM {dir} löschen"))
    }

    fn remove_old_helpers(&self, rep: &Report) {
        let name = format!("{HELPER}{}", self.tag);
        let all = self.s.vms(&["name", "config.files.vmPathName", "runtime.powerState"]).unwrap_or_default();
        for (o, p) in all.iter().filter(|(_, p)| text(p, "name") == name && text(p, "runtime.powerState") == "poweredOff") {
            match self.remove_helper(o, &helper_dir(text(p, "config.files.vmPathName"))) {
                Ok(()) => say!(rep, "Alte Hilfs-VM {name} eines abgebrochenen Backups entfernt"),
                Err(e) => say!(rep, "Alte Hilfs-VM {name} nicht entfernt: {e:#}"),
            }
        }
    }
}

impl Checkpoint for Frozen {
    fn consistency(&self) -> &'static str {
        self.how
    }

    fn disks(&self) -> &[VmDisk] {
        &self.disks
    }

    fn open(&mut self, d: &VmDisk) -> Result<Box<dyn DiskReader>> {
        let f = self.files.get(&d.path).context("Platte gehört nicht zum Snapshot")?;
        let s = self.s.clone();
        if let Some(l) = &self.lease {
            let url = l.urls.get(&d.path).context("Platte fehlt im Export")?.clone();
            let open = move || Ok(Box::new(s.download(&url, 0)?) as Body);
            return Ok(Box::new(Export::new(open, f.size, l.received.clone())));
        }
        let (store, path) = split(f.copy.as_ref().unwrap_or(&f.src)).context("Pfad der Platte nicht lesbar")?;
        let flat = format!("{}-flat.vmdk", path.trim_end_matches(".vmdk"));
        let url = s.url(&format!("/folder/{}?dcPath={}&dsName={}", encode(&flat), encode(&self.center_path), encode(store)));
        let open = move |at| Ok(Box::new(s.download(&url, at)?) as Body);
        Ok(Box::new(Direct::new(open, f.size, f.areas.clone())))
    }

    fn release(&mut self) -> Result<()> {
        if std::mem::replace(&mut self.released, true) {
            return Ok(());
        }
        let mut bad = vec![];
        let mut check = |what: &str, r: Result<()>| bad.extend(r.err().map(|e| format!("{what}: {e:#}")));
        check("Export beenden", self.end_export());
        check("Snapshot löschen", self.remove_snapshot());
        for c in self.files.values().filter_map(|f| f.copy.as_ref()) {
            check("Kopie löschen", self.delete_disk(c));
        }
        self.s.logout();
        if bad.is_empty() { Ok(()) } else { Err(anyhow!(bad.join("; "))) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(split("[ds 1] vm/vm.vmdk"), Some(("ds 1", "vm/vm.vmdk")));
        assert!(is_delta("[d] a/a-000001.vmdk") && !is_delta("[d] a/a-1.vmdk") && !is_delta("[d] a/a.vmdk"));
        assert_eq!(helper_dir("[d] bastion-helper-ab/x.vmx"), "[d] bastion-helper-ab");
        for fremd in ["[d] web/web.vmx", "[d] bastion-helper-a/b/x.vmx", "x.vmx", ""] {
            assert_eq!(helper_dir(fremd), "", "{fremd}");
        }
        assert_eq!(encode("a b/ü.vmdk"), "a%20b/%C3%BC.vmdk");
        assert_eq!(unit_of("/vm-2/VirtualLsiLogicSASController0:12"), Some((0, 12)));
        assert_eq!((unit_of("disk-0"), place(6), place(7), place(15)), (None, (0, 6), (0, 8), (1, 0)));
    }
}
