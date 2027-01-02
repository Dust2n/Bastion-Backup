//! Der Dienst: holt Aufträge vom Server und führt sie aus.

use crate::backup::{self, Params};
use crate::browse;
use crate::client::{Client, Store, status};
use crate::config::{Config, Remote};
use crate::hardware::{self, Hardware};
use crate::install::{self, addresses};
use crate::report::{Log, Outcome, Progress, Report, Wish};
use crate::restore::{self, Existing, Rights, Target};
use crate::target::{self, Hypervisor};
use crate::upload::{Cancel, lock};
use crate::vm::{self, Host};
use crate::vmware::{Unconfirmed, VMware};
use crate::{VERSION, say, system};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::human;
use bastion_core::layout::Machine;
use bastion_core::model::{Snapshot, Volume, nullable};
use crossbeam_channel::{RecvTimeoutError, bounded};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

/// So oft meldet der Agent Platten und Hardware.
const DETAILS_EVERY: Duration = Duration::from_secs(6 * 3600);
/// So oft meldet ein Hypervisor seine VMs. Dauert das Auflisten lange, fragt
/// der Agent seltener und sieht dazwischen nur nach, ob sich etwas getan hat.
const VMS_EVERY: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(5 * 60)];
/// Laufende Aufträge, höchstens einer für diesen Rechner und je betreutem Host.
static CURRENT: Mutex<Vec<(i64, Cancel)>> = Mutex::new(vec![]);

/// Bricht laufende Aufträge ab und wartet kurz, bis sie aufgeräumt haben.
pub fn stop() {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        let all = lock(&CURRENT).clone();
        if all.is_empty() {
            return;
        }
        all.iter().for_each(|(_, c)| c.set());
        sleep(Duration::from_millis(100));
    }
}

/// So lange meldet ein wiederhergestelltes System seine Herkunft. Es kann
/// starten, bevor der Server vom Erfolg weiß.
const RESTORED_FOR: Duration = Duration::from_secs(30 * 60);

#[derive(Deserialize)]
struct Job {
    #[serde(default)]
    id: i64,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    params: Value,
    list: Option<browse::Request>,
}

pub struct Agent {
    cfg: Config,
    /// Unter dieser Adresse erreicht eine neue VM den Server.
    guests: String,
    client: Client,
    log: Log,
    machine: String,
    layout: Option<Machine>,
    details: Option<Instant>,
    /// Der Hypervisor, auf dem er läuft.
    local: Option<Box<dyn Hypervisor>>,
    vms: Option<Instant>,
    /// Was beim letzten Nachsehen lief, und wann es wieder so weit ist.
    glance: Option<(String, Instant)>,
    restored: Option<(Value, Instant)>,
    /// Gesetzt, wenn er für einen VMware-Host fragt.
    remote: Option<(Remote, VMware)>,
    about: String,
    /// Der betreute Host antwortete beim letzten Mal nicht.
    unreachable: bool,
    /// Betreute Hosts und das Zeichen, das ihren Thread beendet.
    remotes: Remotes,
}

type Remotes = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

fn restored_path() -> PathBuf {
    system::config_path().with_file_name("restored.json")
}

/// Notiz des Rettungssystems im wiederhergestellten System.
fn restored() -> Option<(Value, Instant)> {
    let v: Option<Value> = serde_json::from_slice(&fs::read(restored_path()).ok()?).ok();
    let v = v.filter(|v| v["job_id"].as_i64().is_some_and(|n| n != 0));
    if v.is_none() {
        let _ = fs::remove_file(restored_path());
    }
    Some((v?, Instant::now()))
}

impl Agent {
    pub fn new(cfg: Config, log: Log) -> Result<Self> {
        let client = cfg.client()?;
        let machine = hardware::machine_id(&hardware::collect());
        Ok(Self {
            guests: cfg.server.clone(),
            cfg,
            client,
            log,
            machine,
            layout: None,
            details: None,
            local: system::hypervisor(),
            vms: None,
            glance: None,
            restored: restored(),
            remote: None,
            about: String::new(),
            unreachable: false,
            remotes: Remotes::default(),
        })
    }

    /// Handelt für einen Host unter dessen Kennung.
    pub fn for_host(cfg: &Config, guests: String, r: Remote, log: Log) -> Result<Self> {
        let cfg = Config { agent_id: r.agent_id.clone(), secret: r.secret.clone(), remotes: vec![], ..cfg.clone() };
        Ok(Self {
            client: cfg.client()?,
            cfg,
            guests,
            log,
            machine: String::new(),
            layout: None,
            details: None,
            local: None,
            vms: None,
            glance: None,
            restored: None,
            about: String::new(),
            unreachable: false,
            remotes: Remotes::default(),
            remote: Some((r.clone(), VMware::new(r.vmware))),
        })
    }

    /// Betreut einen Host in einem eigenen Thread.
    fn start_remote(&self, r: Remote) -> Result<()> {
        let agent = Self { remotes: self.remotes.clone(), ..Self::for_host(&self.cfg, self.guests.clone(), r.clone(), self.log.clone())? };
        self.stop_remote(&r.agent_id);
        let stop = Arc::new(AtomicBool::new(false));
        lock(&self.remotes).insert(r.agent_id, stop.clone());
        self.log.line(&format!("Betreue VMware-Host {}", r.name));
        thread::spawn(move || agent.poll(&stop));
        Ok(())
    }

    fn stop_remote(&self, id: &str) {
        if let Some(s) = lock(&self.remotes).remove(id) {
            s.store(true, Relaxed);
        }
    }

    /// Was ein betreuter Host an Stelle dieses Rechners meldet.
    fn remote_info(&mut self) -> Option<Value> {
        let (r, host) = self.remote.as_ref()?;
        if self.details.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            self.details = Some(Instant::now());
            match host.about() {
                Ok(a) => self.about = a,
                Err(e) => self.log.line(&format!("{}: {e:#}", r.name)),
            }
        }
        let address = r.vmware.address();
        let ip = address.rsplit_once(':').filter(|(h, _)| !h.contains(':')).map_or(address, |(h, _)| h);
        Some(json!({"hostname": r.name, "os": "vmware", "os_version": self.about, "version": VERSION, "ips": [ip]}))
    }

    fn host(&self) -> Option<&dyn Host> {
        match (&self.remote, &self.local) {
            (Some((_, h)), _) => Some(h),
            (_, h) => h.as_ref().map(|h| h.host()),
        }
    }

    fn target(&self) -> Option<&dyn target::Target> {
        match (&self.remote, &self.local) {
            (Some((_, h)), _) => Some(h),
            (_, h) => h.as_ref().map(|h| h.target()),
        }
    }

    /// Der Host, der eine VM anlegt, für den Nachweis.
    fn record(&self, kind: &str) -> Value {
        let kind = target::hypervisor(kind);
        if let Some((r, _)) = &self.remote {
            return json!({"name": r.name, "kind": kind, "software": format!("Bastion {VERSION}"), "environment": self.about});
        }
        let (software, environment, hardware) = this_machine();
        json!({"name": system::hostname(), "kind": kind, "software": software, "environment": environment, "hardware": hardware})
    }

    fn info(&mut self) -> Value {
        let mut v = self.remote_info().unwrap_or_else(|| self.own_info());
        if self.vms.is_none_or(|t| t <= Instant::now()) || self.changed() {
            let begun = Instant::now();
            match self.host().map(|h| h.list()) {
                Some(Ok(vms)) => {
                    self.host().into_iter().for_each(|h| h.tidy(&vms, &self.log));
                    v["vms"] = json!(vms);
                    self.unreachable = false;
                }
                Some(Err(e)) => {
                    self.log.line(&format!("VMs des Hosts: {e:#}"));
                    self.unreachable = self.remote.is_some();
                }
                None => {}
            }
            match self.target().filter(|_| !self.unreachable).map(|t| t.info()) {
                Some(Ok(i)) => v["vm_target"] = json!(i),
                Some(Err(e)) => self.log.line(&format!("VM-Ziel: {e:#}")),
                None => {}
            }
            // Ein ausgefallener Host soll bald wieder als online gelten
            let pause = if self.unreachable { VMS_EVERY[0] } else { (begun.elapsed() * 20).clamp(VMS_EVERY[0], VMS_EVERY[1]) };
            self.vms = Some(Instant::now() + pause);
        }
        // Ändert sich mit jeder VM, die startet
        if let Some(m) = self.target().and_then(|t| t.memory()) {
            v["vm_memory"] = json!(m);
        }
        v["unreachable"] = json!(self.unreachable);
        v
    }

    /// Kam seit der letzten Liste eine VM dazu, ist eine weg oder lief eine an?
    fn changed(&mut self) -> bool {
        if self.glance.as_ref().is_some_and(|(_, t)| *t > Instant::now()) {
            return false;
        }
        let begun = Instant::now();
        // Schlägt es fehl, kommt die Liste zu ihrer Zeit
        let Some(Ok(now)) = self.host().and_then(|h| h.glance()) else { return false };
        let next = Instant::now() + (begun.elapsed() * 20).clamp(VMS_EVERY[0], VMS_EVERY[1]);
        self.glance.replace((now, next)).is_some_and(|(old, _)| Some(&old) != self.glance.as_ref().map(|g| &g.0))
    }

    fn own_info(&mut self) -> Value {
        let (ips, macs) = addresses();
        let mut v = json!({"hostname": system::hostname(), "os": std::env::consts::OS, "os_version": system::os_version(),
            "arch": system::arch(), "version": VERSION, "ips": ips, "macs": macs, "machine_id": self.machine, "lists": true});
        if let Some((r, _)) = &self.restored {
            v["restored"] = r.clone();
        }
        if self.details.is_none_or(|t| t.elapsed() > DETAILS_EVERY) {
            self.details = Some(Instant::now());
            v["hardware"] = json!(hardware::collect());
            v["sid"] = json!(system::sid().unwrap_or_default());
            match system::layout() {
                Ok(m) => {
                    v["layout"] = json!(m);
                    self.layout = Some(m);
                }
                Err(e) => self.log.line(&format!("Layout: {e:#}")),
            }
        }
        v
    }

    pub fn run(self) {
        self.log.line(&format!("Bastion-Agent {VERSION} verbindet mit {}", self.cfg.server));
        if let Some(job) = system::staged_job() {
            let msg = "Rettungssystem wurde nicht ausgeführt oder vor dem Löschen der Festplatte abgebrochen; das alte System läuft weiter";
            let body = json!({"success": false, "message": msg});
            if let Err(e) = self.client.tell(&format!("/api/agent/jobs/{job}/stale"), &body, Duration::from_secs(30)) {
                self.log.line(&format!("Auftrag {job} nicht gemeldet: {e:#}"));
            }
        }
        for r in self.cfg.remotes.clone() {
            let name = r.name.clone();
            self.start_remote(r).unwrap_or_else(|e| self.log.line(&format!("{name}: {e:#}")));
        }
        self.poll(&AtomicBool::new(false));
    }

    pub fn poll(mut self, stop: &AtomicBool) {
        if let Some(h) = &self.local {
            h.target().tidy(&self.log);
        }
        let mut pause = Duration::from_secs(5);
        while !stop.load(Relaxed) {
            let info = self.info();
            match self.client.post::<Job>("/api/agent/poll", &info, Duration::from_secs(90)) {
                Ok(job) => {
                    pause = Duration::from_secs(5);
                    if self.restored.as_ref().is_some_and(|(_, t)| t.elapsed() > RESTORED_FOR) {
                        self.restored = None;
                        let _ = fs::remove_file(restored_path());
                    }
                    if let Some(job) = job.filter(|_| !stop.load(Relaxed)) {
                        self.handle(job);
                    }
                }
                Err(e) => {
                    // Der Server weiß nicht, ob er die Angaben bekommen hat
                    (self.details, self.vms) = (None, None);
                    if status(&e) == Some(401) {
                        self.log.line(&format!("Server lehnt diesen Agent ab (entfernt?): {e:#}"));
                        pause = Duration::from_secs(300);
                    } else {
                        self.log.line(&format!("Server nicht erreichbar: {e:#}"));
                    }
                    sleep(pause);
                    pause = if pause < Duration::from_secs(60) { pause * 2 } else { pause };
                }
            }
        }
    }

    fn list(&self, r: browse::Request) {
        let (c, log) = (self.client.clone(), self.log.clone());
        thread::spawn(move || browse::answer(&c, &log, &r));
    }

    fn handle(&mut self, job: Job) {
        if let Some(r) = job.list {
            self.list(r);
        } else if job.kind == "identity" && self.remote.is_none() {
            self.adopt(job.params).unwrap_or_else(|e| self.log.line(&format!("Neue Identität nicht übernommen: {e:#}")));
        } else if job.id != 0 {
            self.job(job);
        }
    }

    /// Dieser Rechner ist die Kopie eines anderen, der noch läuft, und
    /// bekommt eine eigene Kennung.
    fn adopt(&mut self, p: Value) -> Result<()> {
        #[derive(Deserialize)]
        struct Identity {
            agent_id: String,
            secret: String,
            #[serde(default)]
            clone_of: String,
            #[serde(default)]
            reason: String,
        }
        let p: Identity = serde_json::from_value(p)?;
        ensure!(!p.agent_id.is_empty() && !p.secret.is_empty(), "Angaben unvollständig");
        // Erst speichern: Nach einem Neustart darf er nicht wieder der andere sein
        let cfg = Config::change(|c| (c.agent_id, c.secret) = (p.agent_id, p.secret))?;
        self.log.line(&format!("{} – dieser Rechner ist jetzt der eigene Agent {} (bisher {})", p.reason, cfg.agent_id, p.clone_of));
        self.client = cfg.client()?;
        self.cfg = cfg;
        (self.details, self.vms) = (None, None);
        Ok(())
    }

    fn job(&mut self, job: Job) {
        self.log.line(&format!("Auftrag {} ({}) gestartet", job.id, job.kind));
        let rep = Report::new(job.id, self.log.clone());
        lock(&CURRENT).push((job.id, rep.cancel.clone()));
        let mut out = thread::scope(|s| {
            let (stop, stopped) = bounded::<()>(0);
            let (this, rep) = (&*self, &rep);
            let reporter = s.spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_secs(3)) {
                    this.report(rep);
                }
            });
            let r = catch_unwind(AssertUnwindSafe(|| this.work(rep, &job)));
            drop(stop);
            let _ = reporter.join();
            match r {
                Ok(Ok(o)) => o,
                Ok(Err(e)) => Outcome { message: format!("{e:#}"), ..Outcome::default() },
                Err(_) => Outcome { message: "interner Fehler, siehe Protokoll des Agents".into(), ..Outcome::default() },
            }
        });
        if rep.cancel.is_set() && !out.success && !out.message.starts_with("abgebrochen") {
            out.message = format!("abgebrochen: {}", out.message);
        }
        self.report(&rep);
        out.log = rep.take().log;
        self.result(job.id, &out);
        if job.kind == "restore_vm" {
            self.vms = None; // die neue VM gleich melden
        }
        self.log.line(&format!("Auftrag {} beendet: {} {}", job.id, if out.success { "Erfolg" } else { "Fehler" }, out.message));
        lock(&CURRENT).retain(|(id, _)| *id != job.id);
        self.after(&job, &out);
    }

    /// Meldet den Stand und erfährt, ob der Auftrag abgebrochen ist.
    fn report(&self, rep: &Report) {
        #[derive(Deserialize)]
        struct Reply {
            #[serde(flatten)]
            wish: Wish,
            list: Option<browse::Request>,
        }
        let p: Progress = rep.take();
        let r = self.client.post::<Reply>(&format!("/api/agent/jobs/{}/progress", rep.job), &p, Duration::from_secs(60));
        let Ok(Some(r)) = r else { return };
        if let Some(l) = r.list {
            self.list(l);
        }
        rep.obey(&r.wish);
        rep.obey_cancel(&r.wish);
    }

    fn result(&self, job: i64, out: &Outcome) {
        for n in 0..5 {
            if n > 0 {
                sleep(Duration::from_secs(3));
            }
            match self.client.tell(&format!("/api/agent/jobs/{job}/result"), out, Duration::from_secs(300)) {
                Ok(()) => return,
                Err(e) => self.log.line(&format!("Ergebnis von Auftrag {job} nicht übermittelt: {e:#}")),
            }
        }
    }

    /// Was erst geschieht, wenn der Server das Ergebnis kennt.
    fn after(&self, job: &Job, out: &Outcome) {
        if let Some((r, _)) = &self.remote {
            if job.kind == "uninstall" && out.success {
                self.stop_remote(&r.agent_id);
            }
            return;
        }
        match &*job.kind {
            "uninstall" => {
                install::goodbye("über die Weboberfläche deinstalliert");
                system::uninstall();
                std::process::exit(0);
            }
            // Der Dienst startet danach das neue Programm
            "update" if out.success => std::process::exit(3),
            "restore_image" if out.waiting => {
                let p: ImageParams = serde_json::from_value(job.params.clone()).unwrap_or_default();
                let msg = match &*p.message {
                    "" => "Bastion: Der Computer wird für eine Systemwiederherstellung neu gestartet. Bitte Arbeit speichern.",
                    m => m,
                };
                if let Err(e) = system::reboot(p.delay_sec, msg) {
                    self.log.line(&format!("Neustart fehlgeschlagen: {e:#}"));
                }
            }
            _ => {}
        }
    }

    fn work(&self, rep: &Report, job: &Job) -> Result<Outcome> {
        let p = job.params.clone();
        if let Some((r, _)) = &self.remote {
            return match &*job.kind {
                "backup" => {
                    let p: Params = serde_json::from_value(p).context("Auftrag nicht lesbar")?;
                    ensure!(p.kind == "vm", "von einem VMware-Host lassen sich nur VMs sichern (Backup-Art „VMs“)");
                    self.backup(rep, &p)
                }
                "restore_vm" | "test_vm" => self.build_vm(rep, job),
                "uninstall" => {
                    Config::change(|c| c.remotes.retain(|x| x.agent_id != r.agent_id))?;
                    Ok(Outcome::ok("VMware-Host vom Proxy entfernt"))
                }
                "update" => Ok(Outcome::ok("wird mit dem Agent des Proxys aktualisiert")),
                k => bail!("auf einem VMware-Host nicht möglich: {k}"),
            };
        }
        match &*job.kind {
            "backup" => self.backup(rep, &serde_json::from_value(p).context("Auftrag nicht lesbar")?),
            "restore_files" => self.restore_files(rep, &serde_json::from_value(p).context("Auftrag nicht lesbar")?),
            "restore_vm" | "test_vm" => self.build_vm(rep, job),
            "restore_image" => self.stage(rep, &serde_json::from_value(p).context("Auftrag nicht lesbar")?),
            "update" => install::update(&self.cfg, &self.client, rep, p),
            "uninstall" => Ok(Outcome::ok("Agent wird deinstalliert")),
            "vmware_attach" => self.attach(rep, serde_json::from_value(p).context("Auftrag nicht lesbar")?),
            "vmware_detach" => {
                let id = p["agent_id"].as_str().context("Auftrag unvollständig (Kennung fehlt)")?;
                self.stop_remote(id);
                Config::change(|c| c.remotes.retain(|r| r.agent_id != id))?;
                Ok(Outcome::ok("VMware-Host wird von diesem Agent nicht mehr gesichert"))
            }
            #[cfg(windows)]
            "import_image" => {
                let p = serde_json::from_value(p).context("Auftrag nicht lesbar")?;
                crate::import::run(Arc::new(self.client.clone()), rep, p)
            }
            #[cfg(windows)]
            "acronis_scan" => crate::import::acronis::scan(rep, &serde_json::from_value(p).context("Auftrag nicht lesbar")?),
            #[cfg(unix)]
            "import_image" => bail!("der Import von VHDX-Images ist nur mit einem Windows-Agent möglich"),
            #[cfg(unix)]
            "acronis_scan" => bail!("Acronis-Archive lassen sich nur mit einem Windows-Agent durchsuchen"),
            k => bail!("dieser Agent kann den Auftrag {k} noch nicht"),
        }
    }

    fn build_vm(&self, rep: &Report, job: &Job) -> Result<Outcome> {
        let target = self.target().context("Auf diesem Rechner läuft weder Hyper-V noch Proxmox VE")?;
        let info = target.info()?;
        let mut host = self.record(info.hypervisor());
        // Bei einem vCenter zählt der ESXi-Host, der die VM bekommt
        if let Some(n) = info.nodes.iter().find(|n| job.params["node"] == *n.id) {
            (host["name"], host["environment"]) = (json!(n.name), json!(n.version));
        }
        let r = target::Restore { client: &self.client, target, rep, host, server: &self.guests, fingerprint: &self.cfg.fingerprint };
        r.run(serde_json::from_value(job.params.clone()).context("Auftrag nicht lesbar")?, job.kind == "test_vm")
    }

    fn backup(&self, rep: &Report, p: &Params) -> Result<Outcome> {
        if p.kind == "vm" {
            let host = self.host().context("Auf diesem Rechner läuft weder Hyper-V noch Proxmox VE")?;
            let mut snap = backup::describe(&self.cfg.agent_id, p)?;
            if let Some((r, _)) = &self.remote {
                // Der Rechner, der nur liest, gehört nicht in die Sicherung
                snap = Snapshot { hostname: r.name.clone(), os: "vmware".into(), os_version: self.about.clone(), machine: None, ..snap };
            }
            return vm::backup(host, Arc::new(self.client.clone()), rep, p, snap);
        }
        // Ohne Antwort geht es weiter: Der Server hält Platz zurück und
        // bricht rechtzeitig ab
        let space = |need: i64, full: bool| -> Result<()> {
            #[derive(Deserialize)]
            struct Reply {
                #[serde(default)]
                error: String,
                #[serde(default)]
                warning: String,
            }
            let path = format!("/api/agent/jobs/{}/space", rep.job);
            let Ok(Some(r)) = self.client.post::<Reply>(&path, &json!({"need": need, "full": full}), Duration::from_secs(60)) else {
                return Ok(());
            };
            if !r.warning.is_empty() {
                rep.log(&r.warning);
            }
            if r.error.is_empty() { Ok(()) } else { bail!(r.error) }
        };
        system::low_priority(true);
        let r = backup::run(Arc::new(self.client.clone()), rep, p, backup::describe(&self.cfg.agent_id, p)?, &space);
        system::low_priority(false);
        r
    }

    /// Prüft die Verbindung zu einem VMware-Host und betreut ihn ab jetzt.
    fn attach(&self, rep: &Report, p: AttachParams) -> Result<Outcome> {
        ensure!(!p.remote.agent_id.is_empty() && !p.remote.secret.is_empty(), "Auftrag unvollständig (Kennung fehlt)");
        let r = Remote { vmware: p.conn, ..p.remote };
        let host = VMware::new(r.vmware.clone());
        say!(rep, "Verbinde mit {}", r.vmware.host);
        let answer = |success, message: String, about: &str| Outcome {
            success,
            message,
            vmware: Some(json!({"about": about, "thumbprint": host.seen()})),
            ..Outcome::default()
        };
        match host.about() {
            Ok(about) => {
                say!(rep, "Verbunden: {about}");
                let msg = format!("{} wird von diesem Agent gesichert ({about})", r.name);
                Config::change(|c| {
                    c.remotes.retain(|x| x.agent_id != r.agent_id);
                    c.remotes.push(r.clone());
                })
                .context("Konfiguration nicht gespeichert")?;
                self.start_remote(r)?;
                Ok(answer(true, msg, &about))
            }
            Err(e) if e.is::<Unconfirmed>() => {
                say!(rep, "Zertifikat des Hosts (SHA-256): {}", host.seen());
                Ok(answer(true, "Noch nicht verbunden: Bitte unter „Systeme“ das Zertifikat bestätigen".into(), ""))
            }
            Err(e) => Ok(answer(false, format!("{e:#}"), "")),
        }
    }

    fn restore_files(&self, rep: &Report, p: &FilesParams) -> Result<Outcome> {
        let snap = self.client.snapshot(&p.snapshot_id)?;
        let vol = snap.volumes.iter().find(|v| v.key == p.volume).with_context(|| format!("Volume {} nicht im Backup", p.volume))?;
        let disks = vol.fs == "hyperv"; // Platten von VMs, ohne Angaben eines Dateisystems
        ensure!(
            disks || vol.win_stream == cfg!(windows),
            "Backup stammt von einem anderen Betriebssystem; Dateien bitte über die Weboberfläche herunterladen"
        );
        ensure!(!disks || !p.target.is_empty(), "Für VM-Backups bitte einen Zielordner angeben oder als VM wiederherstellen");
        let root = if p.target.is_empty() { &vol.root } else { &p.target };
        if p.format {
            ensure!(!disks, "Formatieren ist bei VM-Backups nicht möglich");
            ensure!(
                p.target.is_empty() && p.paths.is_empty(),
                "Formatieren ist nur bei Wiederherstellung des ganzen Volumes am Originalort möglich"
            );
            say!(rep, "Formatiere {}", vol.key);
            system::format_volume(&vol.key, &vol.fs, &vol.label)?;
        }
        let rights = match (disks, p.target.is_empty()) {
            (true, _) => Rights::Plain,
            (_, true) => Rights::Full,
            _ => Rights::Restricted,
        };
        let mut sel = p.paths.clone();
        sel.sort();
        say!(rep, "Stelle {} nach {root} wieder her ({} Auswahl)", vol.key, sel.len());
        let mut target = Target::new(Path::new(root), rights, Existing::from(&*p.overwrite))?;
        let st = restore::volume(&|id| self.client.get(id), vol, &mut target, &sel, &rep.cancel, &mut |s| {
            rep.update(|r| r.set(s.files, s.bytes, vol.bytes));
        })?;
        st.named.iter().for_each(|e| say!(rep, "Fehler: {e}"));
        let mut msg = format!("{} Dateien ({}) wiederhergestellt", st.files, human(st.bytes));
        if st.errors > 0 {
            msg += &format!(", {} Fehler", st.errors);
        }
        #[cfg(windows)]
        if target.reboot {
            msg += ", benutzte Dateien werden beim nächsten Neustart ersetzt";
        }
        let (software, environment, hw) = this_machine();
        let report = json!({"software": software, "environment": environment, "target": root, "items": items(vol, &sel),
            "files": st.files, "bytes": st.bytes, "hardware": hw});
        Ok(Outcome { success: st.errors == 0 || st.files > 0, message: msg, report: Some(report), ..Outcome::default() })
    }

    fn stage(&self, rep: &Report, p: &ImageParams) -> Result<Outcome> {
        let disk = self.layout.iter().flat_map(|m| &m.disks).find(|d| if p.disk_number < 0 { d.system } else { d.number == p.disk_number });
        let mut ticket = json!({"server": self.cfg.server, "fingerprint": self.cfg.fingerprint, "token": p.token, "job_id": rep.job,
            "snapshot_id": p.snapshot_id, "disk_number": p.disk_number, "network": system::network()});
        if let Some(d) = disk {
            (ticket["disk_serial"], ticket["disk_size"]) = (json!(d.serial), json!(d.size));
        }
        say!(rep, "Lade Rettungssystem vom Server");
        system::stage(rep.job, &ticket, &|from, to| {
            let mut r = self.client.send(reqwest::Method::GET, &format!("/api/agent/download/{from}"), None, Duration::from_secs(3600))?;
            std::io::copy(&mut r, &mut fs::File::create(to)?)?;
            rep.cancel.check()
        })?;
        Ok(Outcome { waiting: true, ..Outcome::ok(format!("Neustart in das Rettungssystem in {} Sekunden", p.delay_sec)) })
    }
}

#[derive(Deserialize)]
struct AttachParams {
    #[serde(flatten)]
    remote: Remote,
    #[serde(flatten)]
    conn: crate::vmware::Conn,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FilesParams {
    snapshot_id: String,
    volume: String,
    #[serde(deserialize_with = "nullable")]
    paths: Vec<String>,
    /// Leer: an den ursprünglichen Ort.
    target: String,
    overwrite: String,
    format: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ImageParams {
    snapshot_id: String,
    token: String,
    /// -1: die Systemplatte
    disk_number: i64,
    delay_sec: i64,
    message: String,
}

/// Dieser Rechner für einen Nachweis.
pub fn this_machine() -> (String, String, Hardware) {
    (format!("Bastion-Agent {VERSION}"), hardware::environment(), hardware::collect())
}

fn items(vol: &Volume, sel: &[String]) -> Vec<String> {
    if sel.is_empty() {
        return vec![format!("{} (vollständig)", vol.key)];
    }
    let mut out: Vec<_> = sel.iter().take(20).map(|p| format!("{} {p}", vol.key)).collect();
    if sel.len() > 20 {
        out.push(format!("… und {} weitere", sel.len() - 20));
    }
    out
}
