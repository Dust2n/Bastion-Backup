//! Proxmox VE: Der Agent läuft auf dem Host und nutzt dessen Werkzeuge.
//!
//! Eine laufende VM bekommt einen Snapshot ohne Arbeitsspeicher. Antwortet
//! der QEMU-Gastagent, hält Proxmox dafür die Dateisysteme im Gast an. Eine
//! ausgeschaltete VM wird für die Dauer der Sicherung gesperrt.

mod build;

use crate::report::Report;
use crate::say;
use crate::system;
use crate::target::{Info, Memory, Options, Storage, Target};
use crate::vm::{Checkpoint, DiskReader, Host, Vm, VmDisk, VmNic};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::memory;
use bastion_core::model::Id;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

const PREFIX: &str = "bastion";
/// Bleibt auf dem Host für ihn selbst und andere VMs frei.
const RESERVE: i64 = 1 << 30;

type Exec = dyn Fn(&str, &[&str]) -> Result<String> + Send + Sync;

pub struct Proxmox {
    exec: Arc<Exec>,
    net: PathBuf,
    meminfo: PathBuf,
    /// Einstellungen des Clusters, `/etc/pve`.
    pve: PathBuf,
}

/// Speicher, deren Volumes sich als Datei oder Gerät beschreiben lassen:
/// Dateien? Lesen sich neue Volumes als Nullen?
fn storage_kind(kind: &str) -> Option<(bool, bool)> {
    match kind {
        "lvmthin" | "zfspool" | "rbd" => Some((false, true)),
        "lvm" => Some((false, false)),
        "dir" | "nfs" | "cifs" | "btrfs" => Some((true, true)),
        _ => None,
    }
}

type Conf = BTreeMap<String, String>;

/// Zerlegt `local-lvm:vm-100-disk-0,discard=on,size=32G`.
fn options(v: &str) -> (&str, HashMap<&str, &str>) {
    let mut parts = v.split(',');
    let first = parts.next().unwrap_or_default();
    (first, parts.map(|p| p.split_once('=').unwrap_or((p, ""))).collect())
}

fn size(s: &str) -> i64 {
    let (n, unit) = s.split_at(s.len() - s.ends_with(['K', 'M', 'G', 'T']) as usize);
    let shift = "KMGT".find(unit).filter(|_| !unit.is_empty()).map_or(0, |i| 10 * (i as u32 + 1));
    (n.parse::<f64>().unwrap_or(0.0) * (1u64 << shift) as f64) as i64
}

/// Zerlegt `scsi10` in Anschluss und Nummer.
fn slot(k: &str) -> Option<(&str, u32)> {
    let at = k.find(|c: char| c.is_ascii_digit())?;
    Some((&k[..at], k[at..].parse().ok()?)).filter(|(bus, _)| ["scsi", "sata", "ide", "virtio"].contains(bus))
}

fn is_disk(vol: &str, o: &HashMap<&str, &str>) -> bool {
    o.get("media") != Some(&"cdrom") && vol != "none" && vol.contains(':')
}

/// Was hinter der Einstellung „OS Type“ steht. Genauer weiß es Proxmox nicht.
fn os_name(kind: &str) -> &'static str {
    match kind {
        "win11" => "Windows 11 / Server 2022, 2025",
        "win10" => "Windows 10 / Server 2016, 2019",
        "win8" => "Windows 8 / Server 2012",
        "win7" => "Windows 7 / Server 2008 R2",
        k if k.starts_with('w') => "Windows",
        "l24" | "l26" => "Linux",
        "solaris" => "Solaris",
        _ => "",
    }
}

fn vm_of(id: &str, status: &str, c: &Conf) -> Vm {
    let text = |k: &str| c.get(k).cloned().unwrap_or_default();
    let num = |k: &str| c.get(k).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let memory = if num("memory") > 0 { num("memory") } else { 512 };
    let mut vm = Vm {
        id: format!("pve-{id}"),
        name: if text("name").is_empty() { format!("VM{id}") } else { text("name") },
        state: match status {
            "running" => "Running",
            "stopped" => "Off",
            "paused" => "Paused",
            s => s,
        }
        .into(),
        generation: 1,
        path: id.into(),
        cpus: num("cores").max(1) * num("sockets").max(1),
        memory_startup: memory << 20,
        tpm: c.contains_key("tpmstate0"),
        source: "proxmox".into(),
        os_type: text("ostype"),
        os_name: os_name(&text("ostype")).into(),
        scsihw: text("scsihw"),
        machine: text("machine"),
        cpu: text("cpu"),
        agent: text("agent"),
        ..Vm::default()
    };
    // Die Kennung bleibt gleich, wenn die VM umbenannt wird oder umzieht
    let smbios = format!("x,{}", text("smbios1"));
    if let Some(u) = options(&smbios).1.get("uuid").filter(|u| !u.is_empty()) {
        vm.id = (*u).into();
    }
    if (1..memory).contains(&num("balloon")) {
        (vm.dynamic_memory, vm.memory_minimum, vm.memory_maximum) = (true, num("balloon") << 20, memory << 20);
    }
    if text("bios") == "ovmf" {
        vm.generation = 2;
        if options(&text("efidisk0")).1.get("pre-enrolled-keys") == Some(&"1") {
            vm.secure_boot = true;
            let windows = vm.guess_os() == "windows";
            vm.secure_boot_template = if windows { "MicrosoftWindows" } else { "MicrosoftUEFICertificateAuthority" }.into();
        }
    }
    let mut nets: Vec<(u32, &String)> = c.iter().filter_map(|(k, v)| Some((k.strip_prefix("net")?.parse().ok()?, v))).collect();
    nets.sort_unstable();
    for (n, v) in nets {
        let (first, o) = options(v);
        let (model, mac) = first.split_once('=').unwrap_or((first, ""));
        vm.nics.push(VmNic {
            name: format!("net{n}"),
            network: o.get("bridge").copied().unwrap_or_default().into(),
            mac: mac.replace(':', "").to_uppercase(),
            static_mac: !mac.is_empty(),
            vlan: o.get("tag").and_then(|t| t.parse().ok()).unwrap_or(0),
            model: model.into(),
        });
    }
    // Startreihenfolge, danach Anschluss und Nummer
    let boot = format!("x,{}", text("boot"));
    let order: Vec<&str> = options(&boot).1.get("order").map(|o| o.split(';').collect()).unwrap_or_default();
    let mut disks: Vec<_> = c.iter().filter_map(|(k, v)| Some((k, slot(k)?, v))).collect();
    disks.sort_by_key(|(k, s, _)| (order.iter().position(|o| o == k).unwrap_or(usize::MAX), *s));
    for (k, _, v) in disks {
        let (vol, o) = options(v);
        if !is_disk(vol, &o) || o.get("backup") == Some(&"0") {
            continue;
        }
        let rest: Vec<_> = v.split(',').skip(1).filter(|p| !p.starts_with("size=")).collect();
        vm.disks.push(VmDisk {
            path: vol.into(),
            controller: "SCSI".into(),
            location: vm.disks.len() as i64,
            size: o.get("size").map_or(0, |s| size(s)),
            slot: k.clone(),
            options: rest.join(","),
            ..VmDisk::default()
        });
    }
    vm
}

/// `1` oder `enabled=1,fstrim_cloned_disks=1`
fn agent_enabled(v: &str) -> bool {
    let (first, o) = options(v);
    first == "1" || first == "enabled=1" || o.get("enabled") == Some(&"1")
}

/// Neue Geräte erscheinen erst einen Augenblick später.
fn open_soon(p: &Path, write: bool) -> Result<File> {
    let mut n = 0;
    loop {
        match File::options().read(!write).write(write).open(p) {
            Err(_) if n < 50 => n += 1,
            r => return r.with_context(|| format!("{} öffnen", p.display())),
        }
        sleep(Duration::from_millis(200));
    }
}

impl Proxmox {
    /// Der Host, auf dem der Agent läuft, falls es einer ist.
    pub fn here() -> Option<Self> {
        let is = Path::new("/usr/sbin/qm").exists() && Path::new("/etc/pve").exists();
        is.then(|| Self {
            exec: Arc::new(system::run),
            net: "/sys/class/net".into(),
            meminfo: "/proc/meminfo".into(),
            pve: "/etc/pve".into(),
        })
    }

    fn run(&self, name: &str, args: &[&str]) -> Result<String> {
        (self.exec)(name, args)
    }

    fn qm(&self, args: &[&str]) -> Result<String> {
        self.run("qm", args)
    }

    fn config(&self, id: &str) -> Result<Conf> {
        let out = self.qm(&["config", id])?;
        Ok(out.lines().filter_map(|l| l.split_once(": ")).map(|(k, v)| (k.trim().into(), v.trim().into())).collect())
    }

    fn status(&self, id: &str) -> Result<String> {
        Ok(self.qm(&["status", id])?.trim().trim_start_matches("status:").trim().into())
    }

    /// Name, Art und freier Platz aus `pvesm status`.
    fn storages(&self, content: Option<&str>) -> Result<Vec<Storage>> {
        let mut args = vec!["status"];
        args.extend(content.iter().flat_map(|c| ["--content", c]));
        let out = self.run("pvesm", &args)?;
        let line = |l: &str| match l.split_whitespace().collect::<Vec<_>>()[..] {
            [name, kind, state, _, _, free, ..] if name != "Name" && (content.is_none() || state == "active") => {
                Some(Storage { name: name.into(), kind: kind.into(), free: free.parse::<i64>().unwrap_or(0) << 10, ssd: None })
            }
            _ => None,
        };
        Ok(out.lines().filter_map(line).collect())
    }

    fn vm_storages(&self) -> Result<Vec<Storage>> {
        Ok(self.storages(Some("images"))?.into_iter().filter(|s| storage_kind(&s.kind).is_some()).collect())
    }

    /// Name des Clusters und eine Kennung, die nur er hat. Ohne Cluster leer.
    fn cluster(&self) -> (String, String) {
        let text = |f: &str| std::fs::read_to_string(self.pve.join(f)).unwrap_or_default();
        let conf = text("corosync.conf");
        let name = conf.lines().find_map(|l| l.trim().strip_prefix("cluster_name:")).map(str::trim).unwrap_or_default();
        if name.is_empty() {
            return Default::default();
        }
        // Alle Hosts eines Clusters haben dieselbe Zertifizierungsstelle
        (name.into(), Id::of(text("pve-root-ca.pem").as_bytes()).to_string()[..16].into())
    }

    /// Bindet eine Platte auf Ceph als Gerät ein. QEMU spricht Ceph selbst an,
    /// deshalb gibt es sonst oft keins.
    fn map(&self, volume: &str, snap: Option<&str>, write: bool) -> Result<Mapped> {
        let (store, name) = volume.split_once(':').context("Name der Platte nicht lesbar")?;
        let c: serde_json::Value =
            serde_json::from_str(&self.run("pvesh", &["get", &format!("/storage/{store}"), "--output-format", "json"])?)?;
        let text = |k: &str| c[k].as_str().filter(|v| !v.is_empty());
        let mut image = text("pool").unwrap_or("rbd").to_owned();
        for part in text("namespace").into_iter().chain(name.rsplit('/').next()) {
            image += &format!("/{part}");
        }
        image += &snap.map_or(String::new(), |s| format!("@{s}"));
        // Dieselben Angaben, mit denen Proxmox selbst zugreift
        let mut args = vec!["map".to_owned(), image, "--id".into(), text("username").unwrap_or("admin").into()];
        let private = |end: &str| self.pve.join(format!("priv/ceph/{store}.{end}"));
        let (hosts, own) = (text("monhost"), self.pve.join("ceph.conf"));
        let conf = if hosts.is_none() && own.exists() { own } else { private("conf") };
        for (option, file) in [("--conf", conf), ("--keyring", private("keyring"))] {
            if file.exists() {
                args.extend([option.into(), file.to_string_lossy().into_owned()]);
            }
        }
        if let Some(h) = hosts {
            let list: Vec<_> = h.split([' ', ',', ';']).filter(|h| !h.is_empty()).collect();
            args.extend(["--mon-host".into(), list.join(",")]);
        }
        if !write {
            args.push("--read-only".into());
        }
        let out = self.run("rbd", &args.iter().map(|a| &**a).collect::<Vec<_>>()).with_context(|| format!("{volume} einbinden"))?;
        let dev = out.lines().map(str::trim).rfind(|l| l.starts_with('/')).context("rbd nennt kein Gerät")?;
        Ok(Mapped { exec: self.exec.clone(), dev: dev.into() })
    }

    /// Löst Snapshots von Ceph-Platten, die eine abgebrochene Sicherung noch
    /// eingebunden hat.
    fn unmap_old(&self, id: &str) {
        let list: serde_json::Value =
            self.run("rbd", &["showmapped", "--format", "json"]).ok().and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default();
        for m in list.as_array().into_iter().flatten() {
            let text = |k: &str| m[k].as_str().unwrap_or_default();
            if our_snapshot(text("snap")) && ["vm", "base"].iter().any(|p| text("name").starts_with(&format!("{p}-{id}-"))) {
                drop(Mapped { exec: self.exec.clone(), dev: text("device").into() });
            }
        }
    }

    fn iso_storage(&self) -> Result<String> {
        let s = self.storages(Some("iso"))?.into_iter().next();
        Ok(s.context("kein Speicher für ISO-Abbilder auf diesem Host")?.name)
    }

    fn bridges(&self) -> Vec<String> {
        let all = std::fs::read_dir(&self.net).into_iter().flatten().flatten();
        let mut out: Vec<_> =
            all.filter(|e| e.path().join("bridge").exists()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        out.sort();
        out
    }

    /// Arbeitsspeicher des Hosts und was davon frei ist.
    fn host_memory(&self) -> Option<(i64, i64)> {
        let text = std::fs::read_to_string(&self.meminfo).ok()?;
        let get = |k: &str| {
            let v = text.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(':')?.split_whitespace().next()?.parse::<i64>().ok());
            v.map(|n| n << 10)
        };
        Some((get("MemTotal")?, get("MemAvailable")? + get("SwapFree").unwrap_or(0)))
    }

    /// Passt eine VM mit `ram` Byte noch auf den Host? Sonst startet sie
    /// nicht, oder der Kernel beendet später eine andere.
    fn check_memory(&self, ram: i64) -> Result<()> {
        let (total, free) = self.host_memory().context("freier Arbeitsspeicher nicht ermittelbar")?;
        ensure!(
            ram + RESERVE <= free,
            "zu wenig Arbeitsspeicher auf dem Proxmox-Host: die VM braucht {}, frei sind {} von {} und 1 GB bleibt für den Host. \
             Arbeitsspeicher der VM auf höchstens {} verringern oder andere VMs auf dem Host stoppen",
            memory(ram),
            memory(free),
            memory(total),
            memory((free - RESERVE).max(0) >> 20 << 20)
        );
        Ok(())
    }

    /// Entfernt Snapshots einer abgebrochenen Sicherung.
    fn remove_old_snapshots(&self, id: &str, rep: &Report) {
        let out = self.qm(&["listsnapshot", id]).unwrap_or_default();
        for name in out.split_whitespace().filter(|w| our_snapshot(w)) {
            match self.qm(&["delsnapshot", id, name]) {
                Ok(_) => say!(rep, "alten Snapshot {name} eines abgebrochenen Backups gelöscht"),
                Err(e) => say!(rep, "alten Snapshot {name} nicht gelöscht: {e:#}"),
            }
        }
    }
}

fn our_snapshot(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Als Gerät eingebundene Platte auf Ceph. Verschwindet mit diesem Wert.
struct Mapped {
    exec: Arc<Exec>,
    dev: String,
}

impl Mapped {
    /// Direkt nach dem Schließen hält udev das Gerät manchmal noch fest.
    fn unmap(&mut self) -> Result<()> {
        let dev = std::mem::take(&mut self.dev);
        let mut n = 0;
        while !dev.is_empty() {
            match (self.exec)("rbd", &["unmap", &dev]) {
                Err(_) if n < 25 => n += 1,
                r => return r.map(drop).with_context(|| format!("{dev} lösen")),
            }
            sleep(Duration::from_millis(200));
        }
        Ok(())
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        let _ = self.unmap();
    }
}

impl Host for Proxmox {
    fn list(&self) -> Result<Vec<Vm>> {
        let out = self.qm(&["list"])?;
        let mut vms = vec![];
        for l in out.lines() {
            let f: Vec<_> = l.split_whitespace().collect();
            let [id, _, status, ..] = f[..] else { continue };
            if id.parse::<u32>().is_err() {
                continue;
            }
            // Sie kann inzwischen gelöscht sein
            if let Ok(c) = self.config(id)
                && c.get("template").is_none_or(|t| t != "1")
            {
                vms.push(vm_of(id, status, &c));
            }
        }
        vms.sort_by_key(|v| v.name.to_lowercase());
        Ok(vms)
    }

    fn skipped(&self, vm: &Vm) -> Vec<String> {
        let c = self.config(&vm.path).unwrap_or_default();
        let out = c.iter().filter(|(k, v)| {
            let (vol, o) = options(v);
            slot(k).is_some() && is_disk(vol, &o) && o.get("backup") == Some(&"0")
        });
        out.map(|(k, _)| k.clone()).collect()
    }

    fn checkpoint<'a>(&'a self, vm: &Vm, rep: &Report) -> Result<Box<dyn Checkpoint + 'a>> {
        let id = &*vm.path;
        ensure!(!id.is_empty(), "VM-ID fehlt");
        // Die VM kann sich seit der Liste geändert haben
        let (c, status) = (self.config(id)?, self.status(id)?);
        let now = vm_of(id, &status, &c);
        ensure!(!now.disks.is_empty(), "die VM hat keine Platte, die gesichert werden kann");
        let storages = self.storages(None)?;
        if storages.iter().any(|s| s.kind == "rbd") {
            self.unmap_old(id);
        }
        self.remove_old_snapshots(id, rep);
        let mut kinds = HashMap::new();
        for d in &now.disks {
            let (storage, name) = d.path.split_once(':').unwrap_or_default();
            let kind = storages.iter().find(|s| s.name == storage).with_context(|| format!("Speicher {storage} nicht gefunden"))?;
            if let Some(ext) = ["qcow2", "vmdk"].iter().find(|e| name.ends_with(&format!(".{e}"))) {
                bail!("Platte {} ist .{ext}: es werden nur Raw-Platten (LVM, LVM-Thin, ZFS, Ceph, .raw) gesichert", d.path);
            }
            kinds.insert(d.path.clone(), kind.kind.clone());
        }
        let mut cp = Frozen { host: self, id: id.into(), disks: now.disks, kinds, snap: None, locked: false, undo: vec![], how: "offline" };
        if !["running", "paused"].contains(&&*status) {
            self.qm(&["set", id, "--lock", "backup"]).context("VM sperren")?;
            cp.locked = true;
            return Ok(Box::new(cp));
        }
        if let Some((p, kind)) = cp.kinds.iter().find(|(_, k)| !["lvmthin", "zfspool", "rbd"].contains(&&***k)) {
            let storage = p.split(':').next().unwrap_or_default();
            bail!(
                "die VM läuft und Platte {p} liegt auf {storage} ({kind}): ohne Speicher-Snapshot ist sie nicht konsistent lesbar. \
                 VM für das Backup ausschalten oder auf LVM-Thin, ZFS oder Ceph verschieben"
            );
        }
        cp.how = "crash";
        if agent_enabled(&now.agent) {
            if self.qm(&["guest", "cmd", id, "ping"]).is_ok() {
                cp.how = "application";
            } else {
                say!(rep, "QEMU-Gast-Agent der VM {} antwortet nicht: Backup nur absturzkonsistent", vm.name);
            }
        }
        let name = format!("{PREFIX}{}", jiff::Timestamp::now().as_second());
        let text = "Bastion Backup, wird nach dem Backup gelöscht";
        self.qm(&["snapshot", id, &name, "--description", text]).context("Snapshot")?;
        cp.snap = Some(name);
        Ok(Box::new(cp))
    }
}

struct Frozen<'a> {
    host: &'a Proxmox,
    id: String,
    disks: Vec<VmDisk>,
    /// Platte → Art des Speichers
    kinds: HashMap<String, String>,
    snap: Option<String>,
    locked: bool,
    undo: Vec<[String; 4]>,
    how: &'static str,
}

impl Checkpoint for Frozen<'_> {
    fn consistency(&self) -> &'static str {
        self.how
    }

    fn disks(&self) -> &[VmDisk] {
        &self.disks
    }

    fn open(&mut self, d: &VmDisk) -> Result<Box<dyn DiskReader>> {
        if self.kinds[&d.path] == "rbd" {
            let map = self.host.map(&d.path, self.snap.as_deref(), false)?;
            return Raw::open(&map.dev.clone(), Some(map));
        }
        let mut path = self.host.run("pvesm", &["path", &d.path])?.trim().to_owned();
        let name = |n| path.rsplit('/').nth(n).unwrap_or_default();
        let (vg, lv) = (name(1), name(0));
        match (&*self.kinds[&d.path], &self.snap) {
            // Nach einem Neustart des Hosts haben die Platten von VMs, die
            // seitdem nicht liefen, kein Gerät
            ("lvm" | "lvmthin", None) => _ = self.host.run("lvchange", &["-ay", "-Ky", &format!("{vg}/{lv}")])?,
            ("lvmthin", Some(snap)) => {
                let lv = format!("{vg}/snap_{lv}_{snap}");
                self.host.run("lvchange", &["-ay", "-Ky", &lv])?;
                self.undo.push(["lvchange".into(), "-an".into(), lv.clone(), String::new()]);
                path = format!("/dev/{lv}");
            }
            ("zfspool", Some(snap)) => {
                let set = path.trim_start_matches("/dev/zvol/").to_owned();
                self.host.run("zfs", &["set", "snapdev=visible", &set])?;
                self.undo.push(["zfs".into(), "inherit".into(), "snapdev".into(), set]);
                path = format!("{path}@{snap}");
            }
            _ => {}
        }
        Raw::open(&path, None)
    }

    fn release(&mut self) -> Result<()> {
        for c in self.undo.drain(..).rev() {
            let args: Vec<_> = c[1..].iter().map(|s| &**s).filter(|s| !s.is_empty()).collect();
            let _ = self.host.run(&c[0], &args);
        }
        let snap = match self.snap.take() {
            Some(s) => self.host.qm(&["delsnapshot", &self.id, &s]).map(drop),
            None => Ok(()),
        };
        if std::mem::take(&mut self.locked) {
            self.host.qm(&["unlock", &self.id])?;
        }
        snap
    }
}

/// `f` steht vorn: Erst danach lässt sich das Gerät lösen.
struct Raw {
    f: File,
    size: u64,
    _map: Option<Mapped>,
}

impl Raw {
    fn open(path: &str, map: Option<Mapped>) -> Result<Box<dyn DiskReader>> {
        use std::io::{Seek, SeekFrom};
        let mut f = open_soon(Path::new(path), false)?;
        let size = f.seek(SeekFrom::End(0))?;
        Ok(Box::new(Self { f, size, _map: map }))
    }
}

impl DiskReader for Raw {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, b: &mut [u8], at: u64) -> Result<()> {
        Ok(self.f.read_exact_at(b, at)?)
    }
}

impl Target for Proxmox {
    fn info(&self) -> Result<Info> {
        // Aus einem Image wird eine VM über die Rettungs-CD
        let iso = self.iso_storage().is_ok();
        let (cluster, cluster_id) = self.cluster();
        Ok(Info {
            kind: "proxmox",
            boot_test: true,
            image_boot_test: iso,
            image_vm: iso,
            storages: self.vm_storages()?,
            bridges: self.bridges(),
            memory: self.memory(),
            cluster,
            cluster_id,
            ..Info::default()
        })
    }

    fn memory(&self) -> Option<Memory> {
        self.host_memory().map(|(total, free)| Memory { total, most: (free - RESERVE).max(0) })
    }

    fn create<'a>(&'a self, vm: Vm, opt: Options, rep: &'a Report) -> Result<Box<dyn crate::target::Build + 'a>> {
        Ok(Box::new(build::Build::create(self, vm, opt, rep)?))
    }
}

#[cfg(test)]
mod tests;
