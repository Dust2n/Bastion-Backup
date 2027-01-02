//! Legt VMs aus Sicherungen an.
//!
//! Die Platten einer gesicherten VM schreibt der Agent direkt in die neuen
//! virtuellen Platten. Ein ganzes System (Image) schreibt das Rettungssystem,
//! das dafür in der neuen VM startet.

use crate::VERSION;
use crate::client::{Client, Store};
use crate::hardware::{Hardware, HardwareDisk};
use crate::report::{Log, Outcome, Progress, Report};
use crate::restore::{self, Content, Sink};
use crate::say;
use crate::upload::Cancel;
use crate::vm::{Host, Meta, Vm, VmDisk};
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::model::{Kind, Node, Snapshot, Volume, zero};
use bastion_core::{human, layout, random};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::time::{Duration, Instant};

/// Auswahl im Dialog zum Wiederherstellen.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Options {
    /// Die VM wird nach dem Test wieder gelöscht.
    #[serde(skip)]
    pub test: bool,
    pub cluster: String,
    pub csv: String,
    /// Netz, in dem das Rettungssystem den Server erreicht.
    pub recovery_switch: String,
    /// VLAN dieses Netzes, 0: keins.
    pub recovery_vlan: i64,
    pub cpus: i64,
    pub memory_mib: i64,
    pub name: String,
    /// Leer: Netzwerkkarten ohne Verbindung.
    pub network: String,
    pub path: String,
    pub storage: String,
    /// ESXi-Host, wenn ein vCenter das Ziel ist.
    pub node: String,
    pub vmid: i64,
    pub os_type: String,
    pub keep_mac: bool,
    pub start: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Params {
    /// Beim Starttest: Kennung der VM oder `@image`.
    vm: String,
    snapshot_id: String,
    volume: String,
    #[serde(flatten)]
    options: Options,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Storage {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub free: i64,
    /// SSD oder Festplatte? Nur, wenn der Host es sagt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssd: Option<bool>,
}

/// Was der Host anbietet.
#[derive(Serialize, Default)]
pub struct Info {
    /// `hyperv`, `proxmox` oder `vmware`. Leer bei einem vCenter: Dort
    /// entstehen VMs auf einem seiner `nodes`.
    pub kind: &'static str,
    pub boot_test: bool,
    pub image_boot_test: bool,
    pub image_vm: bool,
    pub storages: Vec<Storage>,
    pub bridges: Vec<String>,
    #[serde(skip_serializing_if = "zero")]
    pub switches: Vec<String>,
    /// Ordner für neue VMs.
    #[serde(skip_serializing_if = "zero")]
    pub path: String,
    #[serde(skip_serializing_if = "zero")]
    pub cluster: String,
    /// Unterscheidet Cluster mit demselben Namen.
    #[serde(skip_serializing_if = "zero")]
    pub cluster_id: String,
    /// Adresse des vCenters, das einen ESXi-Host verwaltet.
    #[serde(skip_serializing_if = "zero")]
    pub vcenter: String,
    /// Die ESXi-Hosts eines vCenters.
    #[serde(skip_serializing_if = "zero")]
    pub nodes: Vec<Member>,
    #[serde(skip_serializing_if = "zero")]
    pub csvs: Vec<Csv>,
    #[serde(skip_serializing_if = "zero")]
    pub cluster_error: String,
    #[serde(flatten)]
    pub memory: Option<Memory>,
}

impl Info {
    /// Womit neue VMs laufen.
    pub fn hypervisor(&self) -> &'static str {
        if self.nodes.is_empty() { self.kind } else { "vmware" }
    }
}

/// Ein ESXi-Host eines vCenters. Ohne Cluster bleibt dessen Name leer.
#[derive(Serialize, Default, Clone, Debug, PartialEq)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub version: String,
    pub cluster: String,
    pub cluster_id: String,
    pub online: bool,
    pub maintenance: bool,
    pub storages: Vec<Storage>,
    pub bridges: Vec<String>,
    #[serde(flatten)]
    pub memory: Option<Memory>,
}

/// Arbeitsspeicher des Hosts in Byte.
#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct Memory {
    #[serde(rename = "memory")]
    pub total: i64,
    /// So viel kann eine neue VM höchstens bekommen.
    #[serde(rename = "memory_max")]
    pub most: i64,
}

/// Gemeinsames Volume eines Clusters.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(default)]
pub struct Csv {
    pub id: String,
    pub path: String,
    pub free: i64,
}

pub trait Target {
    /// Entfernt, was von abgebrochenen Aufträgen übrig ist, einmal beim Start.
    fn tidy(&self, _: &Log) {}
    fn info(&self) -> Result<Info>;
    /// Arbeitsspeicher, falls er sich ohne Umweg ablesen lässt.
    fn memory(&self) -> Option<Memory> {
        None
    }
    /// Prüft die Auswahl und legt die leere VM an. Bei einem Fehler bleibt
    /// nichts zurück.
    fn create<'a>(&'a self, vm: Vm, opt: Options, rep: &'a Report) -> Result<Box<dyn Build + 'a>>;
}

/// Der Host, auf dem der Agent läuft: Er sichert dessen VMs und legt neue an.
pub trait Hypervisor: Send + Sync {
    fn host(&self) -> &dyn Host;
    fn target(&self) -> &dyn Target;
}

impl<T: Host + Target> Hypervisor for T {
    fn host(&self) -> &dyn Host {
        self
    }

    fn target(&self) -> &dyn Target {
        self
    }
}

/// Eine VM im Bau.
pub trait Build {
    fn disk(&mut self, d: &VmDisk, size: i64) -> Result<Box<dyn DiskWriter>>;
    /// Startet das Rettungssystem in der VM.
    fn boot_rescue(&mut self, iso: &mut dyn Read, ticket: &[u8]) -> Result<()>;
    fn stopped(&self) -> Result<bool>;
    /// Macht die VM fertig und liefert eine kurze Beschreibung.
    fn finish(&mut self) -> Result<String>;
    fn abort(&mut self);
    /// Startet die Testkopie und wartet auf eine Antwort des Gastsystems.
    fn check_boot(&self, end: Instant, cancel: &Cancel) -> Result<()>;
    fn remove_test(&mut self) -> Result<()>;
}

pub trait DiskWriter {
    fn write_at(&mut self, b: &[u8], at: u64) -> Result<()>;
    /// Nicht beschriebene Bereiche lesen sich als Nullen.
    fn zeroed(&self) -> bool;
    fn close(self: Box<Self>) -> Result<()>;
}

struct Disks<'a> {
    build: &'a mut dyn Build,
    rep: &'a Report,
    /// Datei in der Sicherung → Platte
    files: HashMap<String, VmDisk>,
    total: i64,
    read: i64,
    written: i64,
    count: usize,
}

struct Disk<'a> {
    w: &'a mut dyn DiskWriter,
    rep: &'a Report,
    at: u64,
    total: i64,
    read: &'a mut i64,
    written: &'a mut i64,
}

impl Content for Disk<'_> {
    fn write_all(&mut self, b: &[u8]) -> Result<()> {
        if !self.w.zeroed() || b.iter().any(|x| *x != 0) {
            self.w.write_at(b, self.at)?;
            *self.written += b.len() as i64;
        }
        self.at += b.len() as u64;
        *self.read += b.len() as i64;
        self.rep.update(|p| p.set(0, *self.read, self.total));
        Ok(())
    }
}

impl Sink for Disks<'_> {
    fn write(&mut self, n: &Node, content: &mut dyn FnMut(&mut dyn Content) -> Result<()>) -> Result<()> {
        let Some(d) = self.files.get(&n.path).filter(|_| n.kind == Kind::File) else { return Ok(()) };
        let mut w = self.build.disk(&VmDisk { size: d.size.max(n.size), ..d.clone() }, n.size)?;
        let r =
            content(&mut Disk { w: &mut *w, rep: self.rep, at: 0, total: self.total, read: &mut self.read, written: &mut self.written });
        let closed = w.close();
        r?;
        closed?;
        self.count += 1;
        Ok(())
    }
}

pub fn hypervisor(kind: &str) -> &'static str {
    match kind {
        "proxmox" => "Proxmox VE",
        "vmware" => "VMware ESXi",
        _ => "Hyper-V",
    }
}

/// Virtuelle Hardware einer VM für den Nachweis.
fn vm_hardware(vm: &Vm, kind: &str) -> Hardware {
    let hv = hypervisor(kind);
    let machine = if vm.machine.is_empty() { String::new() } else { format!(" ({})", vm.machine) };
    let disk = |d: &VmDisk| HardwareDisk {
        name: format!("{} {}", d.slot, d.path.rsplit(['/', '\\']).next().unwrap_or_default()).trim().into(),
        size: d.size,
        ..HardwareDisk::default()
    };
    Hardware {
        manufacturer: hv.into(),
        model: format!("VM {}{machine}", vm.name),
        hypervisor: hv.into(),
        threads: vm.cpus.max(0) as usize,
        memory: vm.memory_startup,
        firmware: if vm.generation == 2 { "uefi" } else { "bios" }.into(),
        cpu: vm.cpu.clone(),
        disks: vm.disks.iter().map(disk).collect(),
        ..Hardware::default()
    }
}

/// Die gesicherte VM und ihr Host.
pub fn source(vm: &Vm, host: &str, snap: &Snapshot) -> Value {
    let kind = match &*vm.source {
        "proxmox" => "Proxmox-VM",
        "vmware" => "VMware-VM",
        _ => "Hyper-V-VM",
    };
    let host = if host.is_empty() { &snap.hostname } else { host };
    json!({"name": vm.name, "kind": kind, "hardware": vm_hardware(vm, &vm.source),
        "host": {"name": host, "kind": hypervisor(&vm.source), "hardware": snap.machine, "environment": snap.os_version}})
}

fn test_name() -> Result<String> {
    Ok(random::<10>()?.iter().fold("btest-".into(), |s, b| s + &format!("{b:02x}")))
}

pub struct Restore<'a> {
    pub client: &'a Client,
    pub target: &'a dyn Target,
    pub rep: &'a Report,
    /// Der Host für den Nachweis.
    pub host: Value,
    /// Hier meldet sich das Rettungssystem.
    pub server: &'a str,
    pub fingerprint: &'a str,
}

impl Restore<'_> {
    pub fn run(&self, mut p: Params, test: bool) -> Result<Outcome> {
        let snap = self.client.snapshot(&p.snapshot_id)?;
        if test {
            let o = std::mem::take(&mut p.options);
            p.options = Options { test, name: test_name()?, storage: o.storage, ..Options::default() };
            if p.vm == "@image" {
                ensure!(snap.kind == "image" && !o.recovery_switch.is_empty(), "Systemabbild oder Rettungsnetz fehlt");
                (p.options.recovery_switch, p.options.recovery_vlan) = (o.recovery_switch, o.recovery_vlan);
                (p.options.cpus, p.options.memory_mib) = (2, if snap.os == "windows" { 4096 } else { 2048 });
            } else {
                ensure!(snap.kind == "vm", "Starttest erfordert ein VM-Backup");
            }
        }
        if snap.kind == "image" {
            return self.image(&snap, p.options);
        }
        let this = |v: &&Volume| v.key == p.volume && (!test || !p.vm.is_empty() && v.root == p.vm);
        let vol = snap.volumes.iter().find(this).filter(|v| v.fs == "hyperv");
        self.vm(&snap, vol.with_context(|| format!("VM {} nicht im Backup", p.volume))?, p.options)
    }

    fn vm(&self, snap: &Snapshot, vol: &Volume, mut opt: Options) -> Result<Outcome> {
        let (rep, get) = (self.rep, |id: &_| self.client.get(id));
        let mut meta: Meta =
            serde_json::from_slice(&restore::small_file(&get, vol, "vm.json")?).context("vm.json im Backup nicht lesbar")?;
        if opt.name.is_empty() {
            opt.name = format!("{}-restore", meta.vm.name);
        }
        let used = vol.occupied(get)?;
        for d in &mut meta.vm.disks {
            // Eine ganz leere Platte braucht fast nichts, 0 hieße unbekannt
            d.data = meta.files.get(&d.path).and_then(|f| used.get(&format!("disks/{f}"))).map_or(0, |n| (*n).max(1));
        }
        let all = meta.vm.disks.iter();
        let files: HashMap<_, _> = all.filter_map(|d| Some((format!("disks/{}", meta.files.get(&d.path)?), d.clone()))).collect();
        ensure!(!files.is_empty(), "Im Backup dieser VM ist keine Platte");
        let expected = files.len();
        let had_network = !meta.vm.nics.is_empty();
        if opt.test {
            ensure!(expected == meta.vm.disks.len(), "Plattenliste des VM-Backups unvollständig");
            (meta.vm.nics, meta.vm.dynamic_memory, meta.vm.agent) = (vec![], false, "enabled=1".into());
            say!(rep, "Isolierter Starttest für {} aus {}, ohne Netzwerkkarten", vol.key, snap.id);
        }
        let when = meta.time.parse::<jiff::Timestamp>().unwrap_or_default().to_zoned_datetime(jiff::tz::TimeZone::system());
        say!(rep, "Lege VM {} an (aus {} von {}, {})", opt.name, meta.vm.name, meta.host, when.strftime("%d.%m.%Y %H:%M"));
        let created = Vm { name: opt.name.clone(), ..meta.vm.clone() };
        let mut build = self.target.create(meta.vm.clone(), opt.clone(), rep)?;
        let r = (|| {
            let mut disks = Disks { build: &mut *build, rep, files, total: vol.bytes, read: 0, written: 0, count: 0 };
            let st = restore::volume(&get, vol, &mut disks, &["disks".into()], &rep.cancel, &mut |_| ())?;
            ensure!(st.errors == 0, "{}", st.named.join("; "));
            let (count, read, written) = (disks.count, disks.read, disks.written);
            ensure!(count == expected, "Nicht alle gesicherten Platten wiederhergestellt");
            let desc = build.finish()?;
            if opt.test {
                say!(rep, "{desc} · {count} Platten wiederhergestellt");
                return Ok(Outcome::ok(self.confirm(&*build, &vol.key)?));
            }
            let mut msg = format!("{desc}: {count} Platte(n), {} gelesen, {} geschrieben", human(read), human(written));
            if opt.network.is_empty() && had_network {
                msg += "; Netzwerkkarten ohne Verbindung";
            }
            let kind = self.target.info()?.hypervisor();
            let report = json!({"software": format!("Bastion-Agent {VERSION}"), "target": desc, "items": [format!("VM {}", meta.vm.name)],
                "bytes": written, "hardware": vm_hardware(&created, kind), "host": self.host, "source": source(&meta.vm, &meta.host, snap)});
            Ok(Outcome { report: Some(report), ..Outcome::ok(msg) })
        })();
        self.clean_up(&mut *build, &opt, r)
    }

    /// Entfernt Testkopien immer und andere VMs nach einem Fehler.
    fn clean_up(&self, build: &mut dyn Build, opt: &Options, r: Result<Outcome>) -> Result<Outcome> {
        let rep = self.rep;
        if !opt.test {
            if r.is_err() {
                say!(rep, "Räume die halb angelegte VM wieder ab");
                build.abort();
            }
            return r;
        }
        match (build.remove_test(), r) {
            (Ok(()), r) => {
                say!(rep, "Test-VM {} und ihre Testplatten entfernt", opt.name);
                r.map(|o| Outcome { message: o.message + " · Testkopie entfernt", ..o })
            }
            (Err(e), r) => {
                let what = r.map_or_else(|e| format!("{e:#}"), |o| o.message);
                bail!("{what} · Bereinigung fehlgeschlagen, Test-VM {} prüfen: {e:#}", opt.name)
            }
        }
    }

    fn confirm(&self, build: &dyn Build, name: &str) -> Result<String> {
        self.rep.update(|p| {
            p.percent = 99.0;
            p.message = "Isolierter Start · warte bis zu 5 Minuten auf Gast-Rückmeldung".into();
        });
        let begun = Instant::now();
        build
            .check_boot(begun + Duration::from_secs(300), &self.rep.cancel)
            .map_err(|e| anyhow!("{name} · Start nicht bestätigt: {e:#}"))?;
        let msg = format!("{name} · Gastbetriebssystem hat nach {} s geantwortet", begun.elapsed().as_secs());
        self.rep.log(&msg);
        Ok(msg)
    }

    fn image(&self, snap: &Snapshot, mut opt: Options) -> Result<Outcome> {
        let (rep, windows) = (self.rep, snap.os == "windows");
        let disks = layout::image_disks(snap)?;
        ensure!(!opt.recovery_switch.is_empty() && opt.cpus >= 1 && opt.memory_mib >= 2048, "unvollständiges Image-Ziel");
        let kind = self.target.info()?.hypervisor();
        let uefi = layout::machine(snap)?.is_some_and(|m| m.firmware == "uefi");
        opt.os_type = if windows { "windows" } else { "linux" }.into();
        let mut vm = Vm {
            name: opt.name.clone(),
            cpus: opt.cpus,
            memory_startup: opt.memory_mib << 20,
            generation: if uefi { 2 } else { 1 },
            // Dort kennt die Firmware beide Schlüssel von Microsoft, für Windows und
            // für das Rettungssystem
            secure_boot: windows && uefi && kind == "proxmox",
            ..Vm::default()
        };
        if windows {
            vm.secure_boot_template = "MicrosoftWindows".into();
        }
        for (i, d) in disks.iter().enumerate() {
            let controller = if i == 0 && !uefi { "IDE" } else { "SCSI" }.into();
            let path = format!("Disk-{i:02}.vhdx");
            // Nur Hyper-V nennt seine Platten so
            if kind == "hyperv" {
                say!(rep, "Datenträger {} → {path} ({})", d.number, human(d.size));
            } else {
                say!(rep, "Datenträger {} ({})", d.number, human(d.size));
            }
            vm.disks.push(VmDisk { path, size: d.size, data: d.data_size(), controller, location: i as i64, ..VmDisk::default() });
        }
        rep.update(|p| p.message = "Bereite Rettungsmedium und VM vor".into());
        say!(rep, "Lade das Rettungssystem");
        let mut iso = self
            .client
            .send(reqwest::Method::GET, "/api/agent/download/rescue/bastion-rescue-linux.iso", None, Duration::from_secs(3600))
            .context("Rettungssystem")?;
        let mut build = self.target.create(vm, opt.clone(), rep)?;
        let r = (|| {
            let record = self.guest(&mut *build, &mut iso, snap, &opt, kind)?;
            rep.update(|p| {
                p.percent = 98.0;
                p.message = "Entferne Rettungsmedium".into();
            });
            say!(rep, "Image geschrieben, entferne Rettungsmedium und Ticketplatte");
            let desc = build.finish()?;
            let msg = if opt.test {
                say!(rep, "{desc} · Rettungsnetz entfernt");
                self.confirm(&*build, &snap.hostname)?
            } else {
                desc
            };
            Ok(Outcome { report: Some(self.image_record(record, kind, &opt.name, &snap.hostname)), ..Outcome::ok(msg) })
        })();
        self.clean_up(&mut *build, &opt, r)
    }

    /// Ergänzt den Bericht des Rettungssystems um den Host.
    fn image_record(&self, guest: Value, kind: &str, name: &str, source: &str) -> Value {
        let mut r = if guest.is_object() { guest } else { json!({"software": "Bastion-Rettungssystem (ohne Bericht)"}) };
        let name = if name.is_empty() { format!("{source}-restore") } else { name.into() };
        r["host"] = self.host.clone();
        r["target"] = json!(format!("VM {name} auf {}", self.host["name"].as_str().unwrap_or_default()));
        if r["hardware"].is_object() && r["hardware"]["virtual"].as_str().unwrap_or_default().is_empty() {
            r["hardware"]["virtual"] = json!(hypervisor(kind));
        }
        r
    }

    /// Startet das Rettungssystem in der VM und wartet auf sein Ergebnis.
    fn guest(&self, build: &mut dyn Build, iso: &mut dyn Read, snap: &Snapshot, opt: &Options, kind: &str) -> Result<Value> {
        #[derive(Deserialize)]
        struct State {
            #[serde(default)]
            progress: GuestProgress,
            result: Option<Value>,
        }
        #[derive(Deserialize, Default, PartialEq, Clone)]
        #[serde(default)]
        struct GuestProgress {
            percent: f64,
            files: i64,
            bytes: i64,
            total: i64,
            message: String,
        }
        let (rep, path) = (self.rep, format!("/api/agent/jobs/{}/guest", self.rep.job));
        let mut ticket: Value = self.client.post(&path, &Value::Null, Duration::from_secs(60))?.context("kein VM-Ticket")?;
        ensure!(
            ticket["snapshot_id"] == *snap.id && ticket["job_id"] == rep.job && ticket["image_vm"] == true && ticket["token"] != "",
            "ungültiges VM-Ticket"
        );
        ticket["server"] = json!(self.server);
        ticket["fingerprint"] = json!(self.fingerprint);
        ticket["hypervisor"] = json!(kind);
        build.boot_rescue(iso, &serde_json::to_vec(&ticket)?).context("Rettungsstart")?;
        rep.update(|p| p.message = "Warte auf das Rettungssystem".into());
        say!(rep, "Warte auf das Rettungssystem im Netzwerk {}", opt.recovery_switch);
        let mut deadline = Instant::now() + Duration::from_secs(15 * 60);
        let (mut last, mut off) = (GuestProgress::default(), 0);
        for tick in 1.. {
            rep.cancel.sleep(Duration::from_secs(4))?;
            if let Ok(s) = self.client.get_json::<State>(&path, Duration::from_secs(15)) {
                if let Some(mut r) = s.result.filter(Value::is_object) {
                    ensure!(r["success"] == true, "Rettungssystem: {}", r["message"].as_str().unwrap_or_default());
                    return Ok(r["report"].take());
                }
                if s.progress != last || rep.cancel.is_paused() {
                    deadline = Instant::now() + Duration::from_secs(30 * 60);
                    last = s.progress;
                    let l = last.clone();
                    let new = Progress {
                        percent: l.percent,
                        files: l.files,
                        bytes: l.bytes,
                        total: l.total,
                        message: l.message,
                        ..Progress::default()
                    };
                    rep.update(|p| *p = new);
                }
            }
            // Das Rettungssystem meldet sein Ergebnis, bevor es die VM
            // ausschaltet. Zweimal aus ohne Ergebnis ist ein Fehler.
            if tick % 5 == 0 {
                off = if build.stopped().unwrap_or(false) { off + 1 } else { 0 };
                ensure!(
                    off < 2,
                    "die VM ist aus, ohne dass das Rettungssystem ein Ergebnis gemeldet hat (kein DHCP oder kein Zugriff auf Bastion im Rettungsnetz? zu wenig Arbeitsspeicher auf dem Host?)"
                );
            }
            ensure!(Instant::now() < deadline, "keine Rückmeldung vom Rettungssystem, ISO, DHCP und Serverzugriff prüfen");
        }
        unreachable!()
    }
}
