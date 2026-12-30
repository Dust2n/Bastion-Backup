//! Legt eine VM an.
//!
//! Eine VM von Hyper-V bekommt Hardware, mit der ihr System ohne neue
//! Treiber startet: Windows SATA und e1000, Linux VirtIO. Eine VM von
//! Proxmox bekommt ihre eigene Hardware zurück.

use super::{Mapped, Proxmox, RESERVE, open_soon, options, storage_kind};
use crate::report::Report;
use crate::say;
use crate::system;
use crate::target::{self, DiskWriter, Options, Storage};
use crate::upload::Cancel;
use crate::vm::{Vm, VmDisk};
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::{human, random};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

const TICKET_DISK: i64 = 128 << 20;

pub struct Build<'a> {
    host: &'a Proxmox,
    vm: Vm,
    opt: Options,
    rep: &'a Report,
    id: String,
    storage: Storage,
    os: &'static str,
    /// Platte → geplanter Anschluss
    slots: HashMap<String, String>,
    /// Anschlüsse, deren Platte es schon gibt
    made: Vec<String>,
    created: bool,
    /// CD des Rettungssystems
    iso: Option<PathBuf>,
}

/// Macht aus `name` einen Namen, den Proxmox erlaubt (wie im DNS).
pub fn vm_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out = out.trim_matches(['-', '.']).chars().take(63).collect();
    let out = out.trim_matches(['-', '.']);
    if out.is_empty() { "restore".into() } else { out.into() }
}

fn memory(vm: &Vm) -> i64 {
    if vm.memory_startup < 256 << 20 { 1 << 30 } else { vm.memory_startup }
}

/// Partitionstabelle mit einer FAT32-Partition ab 1 MiB.
fn mbr(size: i64) -> Result<[u8; 512]> {
    let mut b = [0; 512];
    b[440..444].copy_from_slice(&random::<4>()?);
    b[447..454].copy_from_slice(&[0xfe, 0xff, 0xff, 0x0c, 0xfe, 0xff, 0xff]);
    b[454..458].copy_from_slice(&2048u32.to_le_bytes());
    b[458..462].copy_from_slice(&((size / 512 - 2048) as u32).to_le_bytes());
    b[510..].copy_from_slice(&[0x55, 0xaa]);
    Ok(b)
}

/// `f` steht vorn: Erst danach lässt sich das Gerät lösen.
struct Disk {
    f: File,
    zeroed: bool,
    map: Option<Mapped>,
}

impl DiskWriter for Disk {
    fn write_at(&mut self, b: &[u8], at: u64) -> Result<()> {
        Ok(self.f.write_all_at(b, at)?)
    }

    fn zeroed(&self) -> bool {
        self.zeroed
    }

    fn close(self: Box<Self>) -> Result<()> {
        let Self { f, map, .. } = *self;
        f.sync_all()?;
        drop(f);
        map.map_or(Ok(()), |mut m| m.unmap())
    }
}

impl<'a> Build<'a> {
    pub fn create(host: &'a Proxmox, vm: Vm, opt: Options, rep: &'a Report) -> Result<Self> {
        ensure!(!opt.name.trim().is_empty(), "Name der VM fehlt");
        let storage = host.vm_storages()?.into_iter().find(|s| s.name == opt.storage);
        let storage = storage
            .with_context(|| format!("Speicher {:?} gibt es auf diesem Host nicht oder er nimmt keine VM-Platten auf", opt.storage))?;
        ensure!(opt.network.is_empty() || host.bridges().contains(&opt.network), "Netzwerk-Bridge {} nicht gefunden", opt.network);
        let thin = storage_kind(&storage.kind).is_some_and(|k| k.1);
        let need: i64 = vm.disks.iter().map(|d| d.size).sum();
        if opt.test {
            // Auf dünn belegtem Speicher zählt nur der Inhalt
            let part = |d: &VmDisk| if thin && (1..d.size).contains(&d.data) { d.data } else { d.size };
            let need = vm.disks.iter().map(part).sum::<i64>() + RESERVE;
            ensure!(
                need > RESERVE && storage.free >= need,
                "nicht genug Platz für die Testplatten: {} nötig mit {} Reserve, {} frei",
                human(need),
                human(RESERVE),
                human(storage.free)
            );
            host.check_memory(vm.memory_startup.max(1 << 30)).context("Test-VM")?;
        } else if !opt.recovery_switch.is_empty() {
            host.check_memory(memory(&vm))?;
        } else if opt.start {
            // Die Daten kommen trotzdem zurück, die VM bleibt nur aus
            host.check_memory(memory(&vm)).unwrap_or_else(|e| say!(rep, "Warnung: {e:#}"));
        }
        ensure!(
            thin || need <= storage.free,
            "Auf {} sind nur {} frei, die Platten brauchen {}",
            storage.name,
            human(storage.free),
            human(need)
        );
        if need > storage.free {
            say!(rep, "Hinweis: Die Platten können auf {} wachsen, frei sind {}", human(need), human(storage.free));
        }
        let id = if opt.vmid == 0 {
            let id = host.run("pvesh", &["get", "/cluster/nextid"])?.trim().trim_matches('"').to_owned();
            ensure!(id.parse::<u32>().is_ok(), "nächste freie VM-ID nicht lesbar: {id:?}");
            id
        } else {
            let id = opt.vmid.to_string();
            ensure!(host.config(&id).is_err(), "VM-ID {id} ist schon vergeben");
            id
        };
        let os = match &*opt.os_type {
            "windows" => "windows",
            "linux" => "linux",
            _ => vm.guess_os(),
        };
        let mut b = Self { host, vm, opt, rep, id, storage, os, slots: HashMap::new(), made: vec![], created: false, iso: None };
        if let Err(e) = b.empty_vm() {
            if b.opt.test && b.created {
                target::Build::remove_test(&mut b).map_err(|r| anyhow!("{e:#}, Test-VM {} prüfen: {r:#}", b.id))?;
            } else {
                target::Build::abort(&mut b);
            }
            return Err(e);
        }
        Ok(b)
    }

    /// Die VM kommt von Proxmox und behält ihre Hardware.
    fn native(&self) -> bool {
        self.vm.source == "proxmox" && (self.opt.os_type.is_empty() || self.opt.os_type == self.vm.guess_os())
    }

    fn windows(&self) -> bool {
        self.os == "windows"
    }

    fn uefi(&self) -> bool {
        self.vm.generation == 2
    }

    fn description(&self) -> String {
        let from = match () {
            () if self.vm.source == "proxmox" => format!("Backup wiederhergestellt: Proxmox-VM {} (ID {}).", self.vm.name, self.vm.path),
            () if !self.opt.recovery_switch.is_empty() => {
                format!("Systemabbild wiederhergestellt ({}).", if self.uefi() { "UEFI" } else { "BIOS" })
            }
            () if self.vm.source == "vmware" => format!("Backup wiederhergestellt: VMware-VM {}.", self.vm.name),
            () => format!("Backup wiederhergestellt: Hyper-V-VM {} (Generation {}).", self.vm.name, self.vm.generation.max(1)),
        };
        format!("Aus einem Bastion-{from}")
    }

    /// Bridge für die Netzwerkkarten. Ohne Auswahl hängen sie an der ersten,
    /// aber mit gezogenem Kabel.
    fn bridge(&self) -> Option<String> {
        if !self.opt.network.is_empty() {
            return Some(format!(",bridge={}", self.opt.network));
        }
        Some(format!(",bridge={},link_down=1", self.host.bridges().first()?))
    }

    fn empty_vm(&mut self) -> Result<()> {
        let (vm, same) = (&self.vm, self.native());
        let own = |v: &str| (same && !v.is_empty()).then(|| v.to_owned());
        let default_os = match (self.os, self.uefi()) {
            ("windows", true) => "win11",
            ("windows", false) => "win10",
            _ => "l26",
        };
        let name = vm_name(&self.opt.name);
        let mut args = vec!["create".to_owned(), self.id.clone()];
        let mut set = |k: &str, v: String| args.extend([format!("--{k}"), v]);
        set("name", name.clone());
        set("ostype", own(&vm.os_type).unwrap_or_else(|| default_os.into()));
        set("cores", vm.cpus.max(1).to_string());
        set("memory", (memory(vm) >> 20).to_string());
        set("description", self.description());
        if vm.dynamic_memory && same && vm.memory_minimum > 0 {
            set("balloon", (vm.memory_minimum >> 20).to_string());
        }
        if let Some(hw) = own(&vm.scsihw).or_else(|| (!self.windows()).then(|| "virtio-scsi-single".into())) {
            set("scsihw", hw);
        }
        // Mit der Vorgabe kvm64 hängen Windows 11 24H2 und Server 2025 beim Start
        set("cpu", own(&vm.cpu).unwrap_or_else(|| "x86-64-v2-AES".into()));
        if self.opt.test {
            set("agent", "enabled=1".into());
        } else if let Some(a) = own(&vm.agent) {
            set("agent", a);
        }
        if self.uefi() {
            let store = &self.storage.name;
            set("machine", "q35".into());
            set("bios", "ovmf".into());
            set("efidisk0", format!("{store}:1,efitype=4m,pre-enrolled-keys={}", vm.secure_boot as u8));
            if vm.tpm {
                set("tpmstate0", format!("{store}:1,version=v2.0"));
                say!(
                    self.rep,
                    "Die VM hatte ein vTPM. Sein Schlüssel ist nicht im Backup, die neue VM bekommt ein neues: \
                     BitLocker im Gast fragt dann nach dem Wiederherstellungsschlüssel."
                );
            }
        } else if let Some(m) = own(&vm.machine) {
            set("machine", m);
        }
        match self.bridge() {
            Some(bridge) => {
                for (i, n) in vm.nics.iter().enumerate() {
                    let mut v = own(&n.model).unwrap_or_else(|| if self.windows() { "e1000" } else { "virtio" }.into());
                    if self.opt.keep_mac && n.mac.len() == 12 && n.mac.is_ascii() {
                        let pairs: Vec<_> = (0..6).map(|i| &n.mac[2 * i..2 * i + 2]).collect();
                        v += &format!("={}", pairs.join(":").to_uppercase());
                    }
                    v += &bridge;
                    if n.vlan > 0 {
                        v += &format!(",tag={}", n.vlan);
                    }
                    set(&format!("net{i}"), v);
                }
            }
            None if !vm.nics.is_empty() => {
                say!(self.rep, "Keine Netzwerk-Bridge auf dem Host: die VM bekommt keine Netzwerkkarte");
            }
            None => {}
        }
        // Erst nach dem Erfolg gehört die Nummer uns. Sonst löschte `abort`
        // eine fremde VM.
        self.host.qm(&args.iter().map(|a| &**a).collect::<Vec<_>>())?;
        self.created = true;

        let id = &self.id;
        if same && vm.disks.iter().all(|d| !d.slot.is_empty()) {
            self.slots = vm.disks.iter().map(|d| (d.path.clone(), d.slot.clone())).collect();
            say!(self.rep, "VM {id} ({name}) auf Proxmox angelegt, Platten an den Original-Anschlüssen");
            return Ok(());
        }
        let (bus, max) = if self.windows() { ("sata", 6) } else { ("scsi", 30) };
        let n = vm.disks.len();
        ensure!(n <= max, "{n} Platten: am {}-Controller sind höchstens {max} möglich", bus.to_uppercase());
        self.slots = vm.boot_order().into_iter().enumerate().map(|(i, d)| (d.path, format!("{bus}{i}"))).collect();
        say!(self.rep, "VM {id} ({name}) auf Proxmox angelegt, Platten an {}", bus.to_uppercase());
        Ok(())
    }

    /// Einstellungen einer Platte von Proxmox ohne die, die nur zum alten
    /// Volume gehören.
    fn disk_options(&self, d: &VmDisk) -> String {
        let keep = !self.opt.test && self.native() && !d.slot.is_empty() && self.slots.get(&d.path) == Some(&d.slot);
        let drop = ["size", "backup", "replicate", "import-from"];
        let all = d.options.split(',').filter(|o| keep && !o.is_empty() && !drop.contains(&o.split('=').next().unwrap_or(o)));
        let own = all.fold(String::new(), |s, o| s + "," + o);
        let trim = self.windows() || ["lvmthin", "zfspool", "rbd"].contains(&&*self.storage.kind);
        if own.is_empty() && trim { ",discard=on".into() } else { own }
    }

    /// Legt ein rohes Volume an und liefert seinen Namen.
    fn alloc(&self, size: i64) -> Result<String> {
        let (store, id) = (&*self.storage.name, &*self.id);
        let file = storage_kind(&self.storage.kind).is_some_and(|k| k.0);
        let kib = ((size + 1023) >> 10).to_string();
        for n in 0..100 {
            let name = format!("vm-{id}-disk-{n}{}", if file { ".raw" } else { "" });
            match self.host.run("pvesm", &["alloc", store, id, &name, &kib, "--format", "raw"]) {
                Ok(out) => {
                    let told = out.split_once("successfully created '").and_then(|(_, r)| r.split_once('\''));
                    return Ok(match told {
                        Some((v, _)) => v.into(),
                        None if file => format!("{store}:{id}/{name}"),
                        None => format!("{store}:{name}"),
                    });
                }
                Err(e) if format!("{e:#}").contains("exist") => {}
                Err(e) => return Err(e),
            }
        }
        bail!("kein freier Name für die Platte gefunden")
    }

    fn open(&self, volume: &str) -> Result<(File, String, Option<Mapped>)> {
        if self.storage.kind == "rbd" {
            let map = self.host.map(volume, None, true)?;
            return Ok((open_soon(Path::new(&map.dev), true)?, map.dev.clone(), Some(map)));
        }
        let path = self.host.run("pvesm", &["path", volume])?.trim().to_owned();
        Ok((open_soon(Path::new(&path), true)?, path, None))
    }

    /// `qm` nennt bei einem Fehlstart nicht den Grund, er steht im
    /// Protokoll von Proxmox.
    fn start(&self) -> Result<()> {
        let since = jiff::Timestamp::now().as_second() - 5;
        let Err(e) = self.host.qm(&["start", &self.id]) else { return Ok(()) };
        match self.task_reason(since) {
            Some(why) if !format!("{e:#}").contains(&why) => Err(anyhow!("{e:#} (Proxmox-Tasklog: {why})")),
            _ => Err(e),
        }
    }

    fn task_reason(&self, since: i64) -> Option<String> {
        let args = ["task", "list", "--vmid", &self.id, "--typefilter", "qmstart", "--limit", "1", "--output-format", "json"];
        let tasks: serde_json::Value = serde_json::from_str(&self.host.run("pvenode", &args).ok()?).ok()?;
        let t = tasks.get(0).filter(|t| t["status"] != "OK" && t["starttime"].as_i64().is_some_and(|s| s >= since))?;
        let log = self.host.run("pvenode", &["task", "log", t["upid"].as_str()?]).ok()?;
        task_log_reason(&log)
    }

    fn set_net(&self, value: &str) -> Result<()> {
        let model = if self.windows() { "e1000" } else { "virtio" };
        self.host.qm(&["set", &self.id, "--net0", &format!("{model}{value}")]).map(drop)
    }

    /// Wartet, bis das Rettungssystem die VM ausgeschaltet hat, und entfernt
    /// CD, Ticketplatte und Rettungsnetz.
    fn finish_guest(&mut self) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(180);
        while !target::Build::stopped(self).unwrap_or(false) {
            ensure!(Instant::now() < end, "VM hat sich nach dem Rettungssystem nicht ausgeschaltet");
            self.rep.cancel.sleep(Duration::from_secs(2))?;
        }
        self.host.qm(&["set", &self.id, "--delete", "ide2,net0"]).context("Rettungsmedium entfernen")?;
        self.host.qm(&["disk", "unlink", &self.id, "--idlist", "ide3", "--force", "1"]).context("Ticketplatte entfernen")?;
        self.remove_iso();
        if self.opt.test {
            return Ok(());
        }
        if let Some(b) = self.bridge() {
            self.set_net(&b)?;
        }
        say!(self.rep, "Rettungsmedium, Ticketplatte und Wiederherstellungsnetz entfernt");
        Ok(())
    }

    fn remove_iso(&mut self) {
        if let Some(p) = self.iso.take() {
            let _ = fs::remove_file(p);
        }
    }

    /// Schreibt das Ticket auf eine kleine FAT32-Platte an `ide3`.
    fn ticket_disk(&self, ticket: &[u8]) -> Result<()> {
        let volume = self.alloc(TICKET_DISK)?;
        // Zuerst anschließen: So verschwindet sie auch mit der VM
        self.host.qm(&["set", &self.id, "--ide3", &volume])?;
        let (f, path, map) = self.open(&volume)?;
        f.write_all_at(&mbr(TICKET_DISK)?, 0)?;
        f.write_all_at(&[0; 1 << 20], 1 << 20)?; // kein altes Dateisystem
        f.sync_all()?;
        drop(f);
        let kib = ((TICKET_DISK - (1 << 20)) >> 10).to_string();
        // -I: Auf Ceph kennt der Kernel die Partition schon als eigenes Gerät
        self.host
            .run("mkfs.vfat", &["-I", "-F", "32", "-n", "BASTION", "--offset", "2048", &path, &kib])
            .context("Ticketplatte formatieren")?;
        let dir = Path::new("/run/bastion").join(format!("ticket-{}", self.id));
        fs::create_dir_all(&dir)?;
        let at = dir.to_string_lossy();
        self.host.run("mount", &["-t", "vfat", "-o", "loop,offset=1048576,umask=077", &path, &at]).context("Ticketplatte einhängen")?;
        let wrote = system::write_private(&dir.join("bastion-vm.json"), ticket);
        self.host.run("umount", &[&at]).context("Ticketplatte aushängen")?;
        let _ = fs::remove_dir(&dir);
        wrote?;
        map.map_or(Ok(()), |mut m| m.unmap())
    }

    /// Eine Test-VM hat keine Netzwerkkarte und trägt noch unseren Namen.
    fn check_test(&self, boot: bool) -> Result<()> {
        ensure!(self.opt.test && self.created && self.opt.name.starts_with("btest-"), "keine eigene Test-VM");
        let c = self.host.config(&self.id)?;
        ensure!(!boot || !c.keys().any(|k| k.starts_with("net")), "Test-VM hat einen Netzwerkadapter");
        ensure!(c.get("name") == Some(&self.opt.name), "Name der Test-VM stimmt nicht mehr überein");
        Ok(())
    }
}

/// Die letzten Zeilen vor dem Fehler, den `qm` selbst schon meldet.
pub fn task_log_reason(log: &str) -> Option<String> {
    let lines: Vec<_> = log.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("TASK ERROR:") && *l != "TASK OK").collect();
    let text = lines[lines.len().saturating_sub(3)..].join("; ");
    let short: String = text.chars().take(400).collect();
    (!text.is_empty()).then(|| if short.len() < text.len() { short + " …" } else { short })
}

impl target::Build for Build<'_> {
    fn disk(&mut self, d: &VmDisk, size: i64) -> Result<Box<dyn DiskWriter>> {
        let slot = self.slots.get(&d.path).cloned();
        let slot = slot.with_context(|| format!("Platte {} steht nicht in den VM-Einstellungen des Backups", d.path))?;
        let volume = self.alloc(size)?;
        let value = format!("{volume}{}", self.disk_options(d));
        debug_assert_eq!(options(&value).0, volume);
        if let Err(e) = self.host.qm(&["set", &self.id, &format!("--{slot}"), &value]) {
            let _ = self.host.run("pvesm", &["free", &volume]);
            return Err(e);
        }
        self.made.push(d.path.clone());
        let (f, _, map) = self.open(&volume)?;
        say!(self.rep, "Platte {volume} ({}) als {slot} angelegt", human(size));
        Ok(Box::new(Disk { f, map, zeroed: storage_kind(&self.storage.kind).is_some_and(|k| k.1) }))
    }

    fn boot_rescue(&mut self, iso: &mut dyn Read, ticket: &[u8]) -> Result<()> {
        let net = self.opt.recovery_switch.clone();
        ensure!(self.host.bridges().contains(&net), "Wiederherstellungsnetz {net:?} ist keine Bridge dieses Hosts");
        for d in self.vm.disks.clone() {
            let mut w = self.disk(&d, d.size)?;
            if !w.zeroed() {
                // Das Rettungssystem erwartet leere Platten
                let zero = vec![0; 1 << 20];
                w.write_at(&zero, 0)?;
                w.write_at(&zero, d.size as u64 - zero.len() as u64)?;
            }
            w.close()?;
        }
        let volume = format!("{}:iso/bastion-rescue-vm{}.iso", self.host.iso_storage()?, self.id);
        let path = PathBuf::from(self.host.run("pvesm", &["path", &volume])?.trim());
        let mut f = File::options().write(true).create_new(true).open(&path).context("Rettungs-ISO ablegen")?;
        self.iso = Some(path);
        std::io::copy(iso, &mut f).context("Rettungs-ISO ablegen")?;
        drop(f);
        say!(self.rep, "Rettungsmedium als {volume} abgelegt");
        self.ticket_disk(ticket)?;
        let tag = if self.opt.recovery_vlan > 0 { format!(",tag={}", self.opt.recovery_vlan) } else { String::new() };
        self.set_net(&format!(",bridge={net}{tag}"))?;
        self.host.qm(&["set", &self.id, "--ide2", &format!("{volume},media=cdrom"), "--boot", "order=ide2"])?;
        self.start()?;
        say!(self.rep, "VM {} startet das Rettungssystem im Netzwerk {net}", self.id);
        Ok(())
    }

    fn stopped(&self) -> Result<bool> {
        Ok(self.host.status(&self.id)? == "stopped")
    }

    fn finish(&mut self) -> Result<String> {
        if !self.opt.recovery_switch.is_empty() {
            self.finish_guest()?;
        }
        let first = self.vm.boot_order().into_iter().find(|d| self.made.contains(&d.path)).context("keine Platte wiederhergestellt")?;
        self.host.qm(&["set", &self.id, "--boot", &format!("order={}", self.slots[&first.path])])?;
        let what = format!("VM {} ({}) auf Proxmox angelegt", self.id, vm_name(&self.opt.name));
        if !self.opt.start {
            return Ok(what);
        }
        if let Err(e) = self.host.check_memory(memory(&self.vm)) {
            say!(self.rep, "VM {} bleibt aus: {e:#}", self.id);
            return Ok(what + ", aber nicht gestartet (zu wenig Arbeitsspeicher auf dem Host)");
        }
        self.start()?;
        Ok(what + " und gestartet")
    }

    fn abort(&mut self) {
        if std::mem::take(&mut self.created) {
            let _ = self.host.qm(&["stop", &self.id]);
            if let Err(e) = self.host.qm(&["destroy", &self.id, "--purge", "--destroy-unreferenced-disks", "1"]) {
                say!(self.rep, "VM {} nicht entfernt: {e:#}", self.id);
            }
        }
        self.remove_iso();
    }

    fn check_boot(&self, end: Instant, cancel: &Cancel) -> Result<()> {
        self.check_test(true)?;
        self.start()?;
        say!(self.rep, "Test-VM {} ohne Netzwerkkarten gestartet, warte auf QEMU-Gastagent", self.id);
        loop {
            let Err(e) = self.host.qm(&["guest", "cmd", &self.id, "ping"]) else { return Ok(()) };
            ensure!(!self.stopped().unwrap_or(false), "Test-VM wurde vor der Gast-Rückmeldung ausgeschaltet");
            if Instant::now() > end {
                return Err(e.context("keine Antwort vom QEMU-Gastagent"));
            }
            cancel.sleep(Duration::from_secs(5))?;
        }
    }

    fn remove_test(&mut self) -> Result<()> {
        self.check_test(false)?;
        if !self.stopped()? {
            self.host.qm(&["stop", &self.id])?;
            sleep(Duration::from_millis(500));
        }
        self.check_test(false)?;
        // Ohne --purge: Nichts anfassen, was nur zufällig die gleiche Nummer hat
        self.host.qm(&["destroy", &self.id])?;
        self.created = false;
        self.remove_iso();
        Ok(())
    }
}
