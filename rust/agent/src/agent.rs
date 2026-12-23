//! Der Dienst: holt Aufträge vom Server und führt sie aus.

use crate::backup::{self, Params};
use crate::browse;
use crate::client::{Client, Store, status};
use crate::config::Config;
use crate::hardware::{self, Hardware};
use crate::install::{self, addresses};
use crate::proxmox::Proxmox;
use crate::report::{Log, Outcome, Progress, Report};
use crate::restore::{self, Existing, Rights, Target};
use crate::target::{self, Target as VmTarget};
use crate::vm::{self, Host};
use crate::{VERSION, say, system};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::human;
use bastion_core::layout::Machine;
use bastion_core::model::{Volume, nullable};
use crossbeam_channel::{RecvTimeoutError, bounded};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

/// So oft meldet der Agent Platten und Hardware.
const DETAILS_EVERY: Duration = Duration::from_secs(6 * 3600);
/// So oft meldet ein Hypervisor seine VMs.
const VMS_EVERY: Duration = Duration::from_secs(5 * 60);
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
    client: Client,
    log: Log,
    machine: String,
    layout: Option<Machine>,
    details: Option<Instant>,
    proxmox: Option<Proxmox>,
    vms: Option<Instant>,
    restored: Option<(Value, Instant)>,
}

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
        Ok(Self { cfg, client, log, machine, layout: None, details: None, proxmox: Proxmox::here(), vms: None, restored: restored() })
    }

    fn info(&mut self) -> Value {
        let (ips, macs) = addresses();
        let mut v = json!({"hostname": system::hostname(), "os": std::env::consts::OS, "os_version": system::os_version(),
            "arch": system::arch(), "version": VERSION, "ips": ips, "macs": macs, "machine_id": self.machine, "lists": true});
        if let Some((r, _)) = &self.restored {
            v["restored"] = r.clone();
        }
        if self.details.is_none_or(|t| t.elapsed() > DETAILS_EVERY) {
            self.details = Some(Instant::now());
            v["hardware"] = json!(hardware::collect());
            match system::layout() {
                Ok(m) => {
                    v["layout"] = json!(m);
                    self.layout = Some(m);
                }
                Err(e) => self.log.line(&format!("Layout: {e:#}")),
            }
        }
        if let Some(h) = self.proxmox.as_ref().filter(|_| self.vms.is_none_or(|t| t.elapsed() > VMS_EVERY)) {
            self.vms = Some(Instant::now());
            match h.list() {
                Ok(vms) => v["vms"] = json!(vms),
                Err(e) => self.log.line(&format!("VMs des Hosts: {e:#}")),
            }
            match h.info() {
                Ok(i) => v["vm_target"] = json!(i),
                Err(e) => self.log.line(&format!("VM-Ziel: {e:#}")),
            }
        }
        v
    }

    pub fn run(mut self) -> ! {
        self.log.line(&format!("Bastion-Agent {VERSION} verbindet mit {}", self.cfg.server));
        if let Some(job) = system::staged_job() {
            let msg = "Rettungssystem wurde nicht ausgeführt oder vor dem Löschen der Festplatte abgebrochen; das alte System läuft weiter";
            let body = json!({"success": false, "message": msg});
            if let Err(e) = self.client.tell(&format!("/api/agent/jobs/{job}/stale"), &body, Duration::from_secs(30)) {
                self.log.line(&format!("Auftrag {job} nicht gemeldet: {e:#}"));
            }
        }
        let mut pause = Duration::from_secs(5);
        loop {
            let info = self.info();
            match self.client.post::<Job>("/api/agent/poll", &info, Duration::from_secs(90)) {
                Ok(job) => {
                    pause = Duration::from_secs(5);
                    if self.restored.as_ref().is_some_and(|(_, t)| t.elapsed() > RESTORED_FOR) {
                        self.restored = None;
                        let _ = fs::remove_file(restored_path());
                    }
                    if let Some(job) = job {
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
        } else if job.kind == "identity" {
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
        let cfg = Config { agent_id: p.agent_id, secret: p.secret, ..self.cfg.clone() };
        // Erst speichern: Nach einem Neustart darf er nicht wieder der andere sein
        cfg.save()?;
        self.log.line(&format!("{} – dieser Rechner ist jetzt der eigene Agent {} (bisher {})", p.reason, cfg.agent_id, p.clone_of));
        self.client = cfg.client()?;
        self.cfg = cfg;
        (self.details, self.vms) = (None, None);
        Ok(())
    }

    fn job(&mut self, job: Job) {
        self.log.line(&format!("Auftrag {} ({}) gestartet", job.id, job.kind));
        let rep = Report::new(job.id, self.log.clone());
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
        self.log.line(&format!("Auftrag {} beendet: {} {}", job.id, if out.success { "Erfolg" } else { "Fehler" }, out.message));
        self.after(&job, &out);
    }

    /// Meldet den Stand und erfährt, ob der Auftrag abgebrochen ist.
    fn report(&self, rep: &Report) {
        #[derive(Deserialize)]
        struct Reply {
            #[serde(default)]
            cancel: bool,
            list: Option<browse::Request>,
        }
        let p: Progress = rep.take();
        let r = self.client.post::<Reply>(&format!("/api/agent/jobs/{}/progress", rep.job), &p, Duration::from_secs(60));
        let Ok(Some(r)) = r else { return };
        if let Some(l) = r.list {
            self.list(l);
        }
        if r.cancel && !rep.cancel.is_set() {
            rep.log("Abbruch durch Administrator");
            rep.cancel.set();
        }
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
        match &*job.kind {
            "backup" => self.backup(rep, &serde_json::from_value(p).context("Auftrag nicht lesbar")?),
            "restore_files" => self.restore_files(rep, &serde_json::from_value(p).context("Auftrag nicht lesbar")?),
            "restore_vm" | "test_vm" => {
                let target = self.proxmox.as_ref().context("Dieser Rechner ist kein Proxmox-Host")?;
                let (server, fingerprint) = (&*self.cfg.server, &*self.cfg.fingerprint);
                let r = target::Restore { client: &self.client, target, rep, server, fingerprint };
                r.run(serde_json::from_value(p).context("Auftrag nicht lesbar")?, job.kind == "test_vm")
            }
            "restore_image" => self.stage(rep, &serde_json::from_value(p).context("Auftrag nicht lesbar")?),
            "update" => install::update(&self.cfg, &self.client, rep, p),
            "uninstall" => Ok(Outcome::ok("Agent wird deinstalliert")),
            "import_image" => bail!("der Import von VHDX-Images ist nur mit einem Windows-Agent möglich"),
            "acronis_scan" => bail!("Acronis-Archive lassen sich nur mit einem Windows-Agent durchsuchen"),
            k => bail!("dieser Agent kann den Auftrag {k} noch nicht"),
        }
    }

    fn backup(&self, rep: &Report, p: &Params) -> Result<Outcome> {
        if p.kind == "vm" {
            let host = self.proxmox.as_ref().context("Auf diesem Rechner ist kein Proxmox VE installiert")?;
            return vm::backup(host, Arc::new(self.client.clone()), rep, p, backup::describe(&self.cfg.agent_id, p)?);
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
        backup::run(Arc::new(self.client.clone()), rep, p, backup::describe(&self.cfg.agent_id, p)?, &space)
    }

    fn restore_files(&self, rep: &Report, p: &FilesParams) -> Result<Outcome> {
        let snap = self.client.snapshot(&p.snapshot_id)?;
        let vol = snap.volumes.iter().find(|v| v.key == p.volume).with_context(|| format!("Volume {} nicht im Backup", p.volume))?;
        let disks = vol.fs == "hyperv"; // Platten von VMs, ohne Angaben eines Dateisystems
        ensure!(
            disks || !vol.win_stream,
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
