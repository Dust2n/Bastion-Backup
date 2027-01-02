//! Sichert VMs eines Hypervisors.
//!
//! Jede VM wird ein Volume: `vm.json` mit ihren Einstellungen und je
//! virtueller Platte eine Datei in `disks`.

use crate::backup::{Params, Tree};
use crate::client::Store;
use crate::report::{Log, Outcome, Report};
use crate::say;
use crate::upload::Uploader;
use anyhow::{Context, Result};
use bastion_core::human;
use bastion_core::model::{Blob, DISK_BLOCK, Kind, Node, Snapshot, Volume, nullable, zero};
use crossbeam_channel::{RecvTimeoutError, bounded};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

/// Feste Blöcke an festen Stellen: Was sich nicht geändert hat, ergibt
/// denselben Block wie beim letzten Mal.
const BLOCK: usize = DISK_BLOCK;

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Vm {
    pub id: String,
    pub name: String,
    pub state: String,
    /// Kennung des ESXi-Hosts, auf dem die VM eines vCenters liegt.
    #[serde(skip_serializing_if = "zero")]
    pub node: String,
    pub generation: i64,
    #[serde(skip_serializing_if = "zero")]
    pub version: String,
    /// Hyper-V: Ordner der Konfiguration, Proxmox: Nummer der VM.
    #[serde(skip_serializing_if = "zero")]
    pub path: String,
    pub cpus: i64,
    pub memory_startup: i64,
    #[serde(skip_serializing_if = "zero")]
    pub dynamic_memory: bool,
    #[serde(skip_serializing_if = "zero")]
    pub memory_minimum: i64,
    #[serde(skip_serializing_if = "zero")]
    pub memory_maximum: i64,
    #[serde(skip_serializing_if = "zero")]
    pub secure_boot: bool,
    #[serde(skip_serializing_if = "zero")]
    pub secure_boot_template: String,
    #[serde(skip_serializing_if = "zero")]
    pub tpm: bool,
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub nics: Vec<VmNic>,
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub disks: Vec<VmDisk>,
    /// Herkunft: leer für Hyper-V, sonst `proxmox` oder `vmware`.
    #[serde(skip_serializing_if = "zero")]
    pub source: String,
    #[serde(skip_serializing_if = "zero")]
    pub os_type: String,
    /// Zum Anzeigen, etwa `Windows 11 Pro`.
    #[serde(skip_serializing_if = "zero")]
    pub os_name: String,
    #[serde(skip_serializing_if = "zero")]
    pub scsihw: String,
    #[serde(skip_serializing_if = "zero")]
    pub machine: String,
    #[serde(skip_serializing_if = "zero")]
    pub cpu: String,
    #[serde(skip_serializing_if = "zero")]
    pub agent: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct VmNic {
    pub name: String,
    #[serde(rename = "switch", skip_serializing_if = "zero")]
    pub network: String,
    #[serde(skip_serializing_if = "zero")]
    pub mac: String,
    #[serde(skip_serializing_if = "zero")]
    pub static_mac: bool,
    #[serde(skip_serializing_if = "zero")]
    pub vlan: i64,
    #[serde(skip_serializing_if = "zero")]
    pub model: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct VmDisk {
    pub path: String,
    /// `SCSI` oder `IDE`
    pub controller: String,
    pub controller_number: i64,
    pub location: i64,
    #[serde(skip_serializing_if = "zero")]
    pub size: i64,
    /// Belegter Teil, wenn bekannt.
    #[serde(skip_serializing_if = "zero")]
    pub data: i64,
    /// Anschluss (`scsi0`) und Einstellungen bei Proxmox.
    #[serde(skip_serializing_if = "zero")]
    pub slot: String,
    #[serde(skip_serializing_if = "zero")]
    pub options: String,
}

impl Vm {
    /// Schließt aus den Einstellungen auf das Betriebssystem.
    pub fn guess_os(&self) -> &'static str {
        let (t, boot) = (&*self.os_type, self.secure_boot_template.to_lowercase());
        let windows = if t.is_empty() {
            self.generation != 2 || !(self.secure_boot && boot != "microsoftwindows" || boot.contains("linux"))
        } else {
            t.starts_with("win") || t == "wxp" || t == "w2k"
        };
        if windows { "windows" } else { "linux" }
    }

    /// Platten in Startreihenfolge: IDE vor SCSI, dann nach Anschluss.
    pub fn boot_order(&self) -> Vec<VmDisk> {
        let mut d = self.disks.clone();
        d.sort_by_key(|d| (!d.controller.eq_ignore_ascii_case("IDE"), d.controller_number, d.location));
        d
    }
}

/// Inhalt von `vm.json`.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Meta {
    pub vm: Vm,
    pub host: String,
    pub consistency: String,
    pub time: String,
    /// Pfad der Platte → Datei in `disks`.
    #[serde(deserialize_with = "nullable")]
    pub files: BTreeMap<String, String>,
}

/// Hypervisor, dessen VMs gesichert werden.
pub trait Host: Send + Sync {
    fn list(&self) -> Result<Vec<Vm>>;
    /// Welche VMs es gibt und ob sie laufen, wenn das viel schneller geht als
    /// sie aufzulisten. Ändert es sich, wird die Liste neu gelesen.
    fn glance(&self) -> Option<Result<String>> {
        None
    }
    /// Hält die Platten einer VM an einem Zeitpunkt fest.
    fn checkpoint<'a>(&'a self, vm: &Vm, rep: &Report) -> Result<Box<dyn Checkpoint + 'a>>;
    /// Räumt auf, was frühere Sicherungen an diesen VMs übrig ließen.
    fn tidy(&self, _: &[Vm], _: &Log) {}
    /// Platten, die der Administrator von Sicherungen ausgenommen hat.
    fn skipped(&self, _: &Vm) -> Vec<String> {
        vec![]
    }
}

pub trait Checkpoint {
    /// `application`, `crash` oder `offline`
    fn consistency(&self) -> &'static str;
    fn disks(&self) -> &[VmDisk];
    /// Was an der VM auffiel, für das Ergebnis.
    fn warning(&self) -> Option<String> {
        None
    }
    fn open(&mut self, d: &VmDisk) -> Result<Box<dyn DiskReader>>;
    /// Gibt die VM wieder frei.
    fn release(&mut self) -> Result<()>;
}

pub trait DiskReader {
    fn size(&self) -> u64;
    fn read_at(&mut self, b: &mut [u8], at: u64) -> Result<()>;
    /// Hier steht, wie weit die Quelle schon ist. Nur für die Anzeige: Über
    /// einen leeren Bereich hinweg kehrt `read_at` lange nicht zurück.
    fn position(&self) -> Option<Arc<AtomicU64>> {
        None
    }
}

/// Die genannten VMs ohne Rücksicht auf Groß- und Kleinschreibung, ohne
/// Namen alle. Dazu die Namen, die es nicht gibt.
fn select(all: Vec<Vm>, names: &[String]) -> (Vec<Vm>, Vec<String>) {
    let want: Vec<_> = names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()).collect();
    if want.is_empty() {
        return (all, vec![]);
    }
    let same = |vm: &Vm, n: &str| vm.name.to_lowercase() == n.to_lowercase();
    let missing = want.iter().filter(|n| !all.iter().any(|vm| same(vm, n))).map(|n| (*n).to_owned()).collect();
    (all.into_iter().filter(|vm| want.iter().any(|n| same(vm, n))).collect(), missing)
}

/// Name nach Anschluss und Datei, eindeutig in der VM: `scsi0-1_daten.raw`.
fn file_name(d: &VmDisk, used: &mut HashSet<String>) -> String {
    let base = d.path.rsplit(['/', '\\']).next().unwrap_or(&d.path);
    let base = base.rsplit_once('.').map_or(base, |(b, _)| b);
    let name = format!("{}{}-{}_{base}", d.controller.to_lowercase(), d.controller_number, d.location);
    let name = name.replace(|c| r#"/\:*?"<>|"#.contains(c), "_");
    let mut out = format!("{name}.raw");
    let mut n = 2;
    while !used.insert(out.clone()) {
        out = format!("{name}-{n}.raw");
        n += 1;
    }
    out
}

struct Run<'a> {
    host: &'a dyn Host,
    rep: &'a Report,
    up: &'a Uploader,
    name: String,
    total: i64,
    bytes: i64,
}

impl Run<'_> {
    fn vm(&mut self, vm: &Vm, warnings: &mut Vec<String>) -> Result<Volume> {
        // Ab hier zählt, was wirklich zu lesen ist
        self.total -= vm.disks.iter().map(|d| d.size).sum::<i64>();
        let (rep, name) = (self.rep, &vm.name);
        let skipped = self.host.skipped(vm).join(", ");
        if !skipped.is_empty() {
            say!(rep, "VM {name}: Platten mit backup=0 ausgelassen: {skipped}");
            warnings.push(format!("VM {name}: Platten mit backup=0 nicht gesichert: {skipped}"));
        }
        say!(rep, "VM {name} ({}): erstelle Checkpoint", vm.state);
        let mut cp = self.host.checkpoint(vm, rep).context("Checkpoint")?;
        warnings.extend(cp.warning().map(|w| format!("VM {name} {w}")));
        let r = self.disks(vm, &mut *cp, warnings);
        if let Err(e) = cp.release() {
            say!(rep, "VM {name}: Checkpoint nicht entfernt: {e:#}");
            warnings.push(format!("VM {name}: Checkpoint noch nicht entfernt, Bastion holt es nach: {e:#}"));
        }
        r
    }

    fn disks(&mut self, vm: &Vm, cp: &mut dyn Checkpoint, warnings: &mut Vec<String>) -> Result<Volume> {
        let (rep, name, consistency) = (self.rep, &vm.name, cp.consistency());
        let shown = match consistency {
            "application" => "anwendungskonsistent",
            "crash" => "absturzkonsistent",
            _ => "ausgeschaltet",
        };
        say!(rep, "VM {name}: Checkpoint erstellt ({shown})");
        if consistency == "crash" {
            warnings.push(format!("VM {name} nur absturzkonsistent gesichert (Integrationsdienste prüfen)"));
        }
        if vm.tpm {
            warnings.push(format!(
                "VM {name} hat ein virtuelles TPM: dessen Schlüssel werden noch nicht gesichert (BitLocker-Wiederherstellungsschlüssel bereithalten)"
            ));
        }
        let now = jiff::Timestamp::now();
        let mtime = now.as_nanosecond() as i64;
        let node = |path: &str, kind| Node { path: path.into(), kind, mtime, ..Node::default() };
        let mut nodes = vec![node("", Kind::Dir), node("disks", Kind::Dir)];
        let mut meta = Meta {
            vm: Vm { disks: vec![], ..vm.clone() },
            host: self.name.clone(),
            consistency: consistency.into(),
            time: now.to_string(),
            files: BTreeMap::new(),
        };
        let mut vol = Volume {
            key: name.clone(),
            root: vm.id.clone(),
            fs: "hyperv".into(),
            snapshot: format!("hyperv-{consistency}"),
            ..Volume::default()
        };
        let mut used = HashSet::new();
        let disks = cp.disks().to_vec();
        self.total += disks.iter().map(|d| d.size).sum::<i64>();
        for mut d in disks {
            let file = file_name(&d, &mut used);
            let mut n = node(&format!("disks/{file}"), Kind::File);
            self.disk(cp, &d, &mut n).with_context(|| d.path.clone())?;
            d.size = n.size;
            vol.bytes += n.size;
            vol.files += 1;
            meta.files.insert(d.path.clone(), file);
            meta.vm.disks.push(d);
            nodes.push(n);
        }
        (vol.size, vol.used) = (vol.bytes, vol.bytes);
        let json = serde_json::to_vec_pretty(&meta)?;
        let len = json.len() as i64;
        nodes.push(Node { size: len, stream_size: len, inline: Some(Blob(json)), ..node("vm.json", Kind::File) });
        vol.files += 1;
        let mut tree = Tree::default();
        nodes.iter().try_for_each(|n| tree.write(n, self.up))?;
        vol.tree = tree.finish(self.up)?;
        say!(rep, "VM {name}: {} Festplatte(n), {}", meta.vm.disks.len(), human(vol.size));
        Ok(vol)
    }

    fn disk(&mut self, cp: &mut dyn Checkpoint, d: &VmDisk, n: &mut Node) -> Result<()> {
        let mut r = cp.open(d)?;
        let size = r.size();
        (n.size, n.stream_size) = (size as i64, size as i64);
        self.total += size as i64 - d.size;
        say!(self.rep, "Lese {} ({})", d.path, human(size as i64));
        let (rep, before, total, path) = (self.rep, self.bytes, self.total, n.path.clone());
        let (read, ahead) = (AtomicU64::new(0), r.position());
        let show = || {
            let at = ahead.as_ref().map_or(0, |a| a.load(Relaxed)).min(size).max(read.load(Relaxed));
            rep.update(|p| {
                p.set(0, before + at as i64, total);
                p.message.clone_from(&path);
            });
        };
        thread::scope(|s| {
            let (_reading, stopped) = bounded::<()>(0);
            if ahead.is_some() {
                s.spawn(|| {
                    let stopped = stopped;
                    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_secs(1)) {
                        show();
                    }
                });
            }
            let (mut buf, mut at, mut last) = (vec![0; BLOCK], 0, None::<Instant>);
            while at < size {
                let b = &mut buf[..(size - at).min(BLOCK as u64) as usize];
                r.read_at(b, at).with_context(|| format!("Lesen bei {at}"))?;
                n.chunks.push(self.up.add(b)?);
                at += b.len() as u64;
                self.bytes += b.len() as i64;
                read.store(at, Relaxed);
                if at == size || last.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                    last = Some(Instant::now());
                    show();
                }
            }
            Ok(())
        })
    }
}

/// Sichert die VMs aus dem Plan. `snap` ist der Kopf aus `backup::describe`.
pub fn backup(host: &dyn Host, store: Arc<dyn Store>, rep: &Report, p: &Params, mut snap: Snapshot) -> Result<Outcome> {
    let (vms, missing) = select(host.list()?, &p.paths);
    for n in &missing {
        say!(rep, "VM {n} gibt es auf diesem Host nicht");
        snap.warnings.push(format!("VM {n} nicht gefunden"));
    }
    if vms.is_empty() {
        let message = "keine passende VM auf diesem Host gefunden".into();
        return Ok(Outcome { message, missing, ..Outcome::default() });
    }
    let total = vms.iter().flat_map(|v| &v.disks).map(|d| d.size).sum();
    say!(rep, "{} VM(s), {} virtuelle Festplatten", vms.len(), human(total));

    let mut failed = vec![];
    let (bytes, new) = thread::scope(|s| -> Result<_> {
        let up = Uploader::start(s, store.clone(), &rep.cancel, p.bandwidth_kbps);
        let mut run = Run { host, rep, up: &up, name: snap.hostname.clone(), total, bytes: 0 };
        for vm in &vms {
            match run.vm(vm, &mut snap.warnings) {
                Ok(v) => snap.volumes.push(v),
                Err(_) if up.failed() => break, // den Grund nennt `finish`
                Err(e) => {
                    say!(rep, "VM {} nicht gesichert: {e:#}", vm.name);
                    snap.warnings.push(format!("VM {} nicht gesichert: {e:#}", vm.name));
                    failed.push(&*vm.name);
                }
            }
        }
        let bytes = run.bytes;
        Ok((bytes, up.finish()?))
    })?;
    // Ist eine inzwischen umgezogen, sichert der Server sie auf ihrem neuen Host
    let mut missing = missing;
    if !failed.is_empty()
        && let Ok(now) = host.list()
    {
        missing.extend(failed.iter().filter(|n| !now.iter().any(|vm| vm.name == **n)).map(|n| (*n).to_owned()));
    }
    let failed = failed.join(", ");
    if snap.volumes.is_empty() {
        return Ok(Outcome { message: format!("keine VM gesichert: {failed}"), missing, ..Outcome::default() });
    }
    snap.volumes[0].new_bytes = new;
    store.finish(&snap).context("Backup konnte nicht abgeschlossen werden")?;
    let mut out = Outcome {
        snapshot_id: snap.id,
        missing,
        ..Outcome::ok(format!("{} VM(s), {} gelesen, {} neu übertragen", snap.volumes.len(), human(bytes), human(new)))
    };
    if !failed.is_empty() {
        // Die anderen VMs sind gesichert, der Auftrag gilt trotzdem als fehlgeschlagen
        out.success = false;
        out.message += &format!("; nicht gesichert: {failed}");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let mut used = HashSet::new();
        let d = |path: &str| VmDisk { path: path.into(), controller: "SCSI".into(), location: 1, ..VmDisk::default() };
        assert_eq!(file_name(&d(r"C:\VMs\daten.vhdx"), &mut used), "scsi0-1_daten.raw");
        assert_eq!(file_name(&d("x/daten.raw"), &mut used), "scsi0-1_daten-2.raw");
        assert_eq!(file_name(&d("lvm:vm-1-disk-0"), &mut used), "scsi0-1_lvm_vm-1-disk-0.raw");
        let g = |secure_boot, t: &str| Vm { generation: 2, secure_boot, secure_boot_template: t.into(), ..Vm::default() }.guess_os();
        assert_eq!(
            [g(true, "MicrosoftWindows"), g(true, "MicrosoftUEFICertificateAuthority"), g(false, "")],
            ["windows", "linux", "windows"]
        );
        let vms = ["Web", "db"].map(|n| Vm { name: n.into(), ..Vm::default() }).to_vec();
        let (sel, missing) = select(vms, &["web ".into(), "fehlt".into(), String::new()]);
        assert_eq!((sel.len(), &*sel[0].name, &missing[..]), (1, "Web", &["fehlt".to_owned()][..]));
    }
}
