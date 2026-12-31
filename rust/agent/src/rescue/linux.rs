//! Rettungssystem unter Linux: Platten einrichten, Netz, Neustart.

use super::Disk;
use super::ui::Server;
use crate::report::Report;
use crate::restore::ntfs::fresh::Fresh;
use crate::restore::{self, Content, Sink};
use crate::say;
use crate::system::{keep_modes, mkfs, run, uefi};
use crate::walk::mft::complete_indexes;
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::human;
use bastion_core::layout::{self, Machine, Partition, Planned};
use bastion_core::model::{Node, Snapshot, Volume as Saved, nullable};
use crossbeam_channel::{Receiver, unbounded};
use rustix::fs::{FallocateFlags, OFlags, fallocate, statfs, syncfs};
use rustix::io::Errno;
use rustix::system::{RebootCommand, reboot as restart};
use rustix::termios::{InputModes, LocalModes, OptionalActions, SpecialCodeIndex, Termios, isatty, tcgetattr, tcgetwinsize, tcsetattr};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write, stdin, stdout};
use std::net::Ipv4Addr;
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

#[path = "winboot.rs"]
pub mod winboot;

const ROOT: &str = "/mnt/bastion-target";
const CONFIG: &str = "/etc/bastion/rescue.json";

// ---------- Konsole ----------

pub struct Console {
    pub keys: Receiver<u8>,
    old: Termios,
}

impl Console {
    pub fn open() -> Option<Self> {
        if !isatty(stdout()) {
            return None;
        }
        let old = tcgetattr(stdin()).ok()?;
        let mut t = old.clone();
        t.input_modes &= !(InputModes::ICRNL | InputModes::INLCR | InputModes::IGNCR | InputModes::IXON | InputModes::ISTRIP);
        t.local_modes &= !(LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN);
        t.special_codes[SpecialCodeIndex::VMIN] = 1;
        t.special_codes[SpecialCodeIndex::VTIME] = 0;
        tcsetattr(stdin(), OptionalActions::Now, &t).ok()?;
        let (tx, keys) = unbounded();
        thread::spawn(move || stdin().lock().bytes().map_while(Result::ok).try_for_each(|b| tx.send(b)));
        Some(Self { keys, old })
    }

    pub fn close(&self) {
        let _ = tcsetattr(stdin(), OptionalActions::Now, &self.old);
    }
}

/// Spalten und Zeilen.
pub fn screen_size() -> (usize, usize) {
    let s = tcgetwinsize(stdout()).ok().filter(|s| s.ws_col >= 40 && s.ws_row >= 15);
    s.map_or((80, 25), |s| (s.ws_col.into(), s.ws_row.into()))
}

/// Zeigt keine Eingaben, solange der Rückgabewert lebt.
pub fn hide_input() -> impl Drop {
    struct Echo(Option<Termios>);
    impl Drop for Echo {
        fn drop(&mut self) {
            let _ = self.0.as_ref().map(|t| tcsetattr(stdin(), OptionalActions::Now, t));
        }
    }
    let old = tcgetattr(stdin()).ok();
    if let Some(mut t) = old.clone() {
        t.local_modes &= !LocalModes::ECHO;
        let _ = tcsetattr(stdin(), OptionalActions::Now, &t);
    }
    Echo(old)
}

pub fn set_keyboard(english: bool) -> bool {
    run("loadkeys", &[if english { "us" } else { "de" }]).is_ok()
}

/// Die Leuchte zeigt den Zustand auch dann, wenn die Tastatur selbst keine hat.
pub fn caps_lock() -> bool {
    let leds = fs::read_dir("/sys/class/leds").into_iter().flatten().flatten();
    let on = |p: PathBuf| fs::read_to_string(p.join("brightness")).is_ok_and(|b| b.trim() != "0");
    leds.filter(|e| e.file_name().to_string_lossy().ends_with("::capslock")).any(|e| on(e.path()))
}

// ---------- Rechner ----------

pub fn configured() -> Server {
    let s: Server = fs::read(CONFIG).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    Server::new(&s.url, &s.fingerprint)
}

pub const PLATFORM: &str = if cfg!(target_arch = "aarch64") { "linux-arm64" } else { "linux-amd64" };
pub const PROGRAM: &str = "bastion-agent";

pub fn in_rescue() -> bool {
    Path::new(CONFIG).exists()
}

pub fn executable(p: &Path) -> Result<()> {
    Ok(fs::set_permissions(p, fs::Permissions::from_mode(0o755))?)
}

/// Macht mit `c` anstelle dieses Programms weiter.
pub fn replace(c: &mut Command) -> Result<()> {
    Err(c.exec().into())
}

/// Der Kernel bringt seine Treiber mit.
pub fn network_drivers(_: &Report) {}
pub fn missing_card() -> String {
    String::new()
}

pub fn prepare() {
    keep_modes();
    let _ = run("udevadm", &["settle"]);
    release();
}

/// Alte Volume-Gruppen halten sonst die Platte fest.
fn release() {
    let _ = run("vgchange", &["-an"]);
}

/// Das Rettungssystem läuft im Arbeitsspeicher, es gibt nichts zu beenden.
fn leave(cmd: RebootCommand, program: &str) {
    rustix::fs::sync();
    let _ = restart(cmd);
    let _ = run(program, &["-f"]);
}

pub fn reboot() {
    leave(RebootCommand::Restart, "reboot");
}

pub fn power_off() {
    leave(RebootCommand::PowerOff, "poweroff");
}

// ---------- Netz ----------

pub fn set_dhcp(card: &str) -> Result<()> {
    let _ = run("dhclient", &["-r", card]);
    let _ = run("ip", &["addr", "flush", "dev", card]);
    run("ip", &["link", "set", card, "up"])?;
    // dhclient hat selbst keine Grenze für die Dauer
    let r = run("timeout", &["30", "dhclient", "-1", card]);
    r.map(drop).map_err(|_| anyhow!("keine Antwort von einem DHCP-Server, bitte das Netzwerkkabel prüfen"))
}

pub fn set_address(card: &str, ip: Ipv4Addr, bits: u32, gateway: Option<Ipv4Addr>, dns: &[Ipv4Addr]) -> Result<()> {
    let _ = run("dhclient", &["-r", card]);
    let _ = run("ip", &["addr", "flush", "dev", card]);
    run("ip", &["link", "set", card, "up"])?;
    run("ip", &["addr", "add", &format!("{ip}/{bits}"), "dev", card])?;
    if let Some(g) = gateway {
        run("ip", &["route", "replace", "default", "via", &g.to_string(), "dev", card])?;
    }
    if !dns.is_empty() {
        let conf: String = dns.iter().fold(String::new(), |s, d| s + &format!("nameserver {d}\n"));
        fs::write("/etc/resolv.conf", conf)?;
    }
    Ok(())
}

// ---------- Platten ----------

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Block {
    #[serde(deserialize_with = "nullable")]
    pub path: String,
    #[serde(rename = "type", deserialize_with = "nullable")]
    pub kind: String,
    #[serde(deserialize_with = "nullable")]
    pub fstype: String,
    #[serde(deserialize_with = "nullable")]
    pub uuid: String,
    #[serde(deserialize_with = "nullable")]
    pub label: String,
    #[serde(deserialize_with = "nullable")]
    pub parttype: String,
    #[serde(deserialize_with = "nullable")]
    pub partuuid: String,
    #[serde(deserialize_with = "nullable")]
    pub partflags: String,
    #[serde(deserialize_with = "nullable")]
    pub pttype: String,
    #[serde(deserialize_with = "nullable")]
    pub ptuuid: String,
    size: Value,
    #[serde(deserialize_with = "nullable")]
    pub serial: String,
    #[serde(deserialize_with = "nullable")]
    pub model: String,
    #[serde(deserialize_with = "nullable")]
    pub tran: String,
    rm: Value,
    #[serde(deserialize_with = "nullable")]
    mountpoint: String,
    #[serde(deserialize_with = "nullable")]
    pub children: Vec<Block>,
}

impl Block {
    pub fn all(&self) -> Vec<&Self> {
        std::iter::once(self).chain(self.children.iter().flat_map(Self::all)).collect()
    }

    /// Echte Platte, nicht nur eine im Arbeitsspeicher.
    pub fn is_disk(&self) -> bool {
        self.kind == "disk" && !["/dev/loop", "/dev/zram", "/dev/ram"].iter().any(|p| self.path.starts_with(p))
    }

    /// Hängt hier etwas davon oder dient als Auslagerung?
    pub fn in_use(&self) -> bool {
        self.all().iter().any(|b| !b.mountpoint.is_empty())
    }

    /// Weder Partitionen noch Dateisystem. Fragt auch die Platte selbst: Ein
    /// Irrtum kostete hier Daten.
    pub fn is_blank(&self) -> bool {
        let none = |b: &Self| b.fstype.is_empty() && b.children.is_empty();
        none(self) && run("wipefs", &["--noheadings", "--output", "TYPE", &self.path]).is_ok_and(|s| s.trim().is_empty())
    }

    pub fn bytes(&self) -> i64 {
        text(&self.size).parse().unwrap_or(0)
    }

    /// Hängt das Dateisystem zum Lesen ein.
    fn mount(&self, dir: &Path) -> bool {
        let (kind, opts) = match &*self.fstype {
            // Streams, Rechte und kurze Namen liest nur `ntfs-3g`, kein Treiber im Kernel
            "ntfs" => ("ntfs-3g", "ro"),
            "xfs" => ("xfs", "ro,norecovery"),
            f @ ("vfat" | "exfat" | "ext2" | "ext3" | "ext4" | "btrfs" | "iso9660" | "udf") => (f, "ro"),
            _ => return false,
        };
        fs::create_dir_all(dir).is_ok() && run("mount", &["-t", kind, "-o", opts, &self.path, &dir.to_string_lossy()]).is_ok()
    }
}

/// lsblk schreibt je nach Version Zahlen und Wahrheitswerte auch als Text.
fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// Alle Geräte, jedes einmal und ohne Zuordnung: `children` ist leer.
pub fn blocks() -> Result<Vec<Block>> {
    lsblk("PATH")
}

/// Platten mit allem, was darauf liegt. Ein Volume auf zwei Platten steht
/// unter beiden.
pub fn tree() -> Result<Vec<Block>> {
    lsblk("NAME,PATH")
}

fn lsblk(name: &str) -> Result<Vec<Block>> {
    #[derive(Deserialize)]
    struct Out {
        blockdevices: Vec<Block>,
    }
    let out = run(
        "lsblk",
        &[
            "-J",
            "-b",
            "-o",
            &format!("{name},TYPE,FSTYPE,UUID,LABEL,PARTTYPE,PARTUUID,PARTFLAGS,PTTYPE,PTUUID,SIZE,SERIAL,MODEL,TRAN,RM,MOUNTPOINT"),
        ],
    )?;
    Ok(serde_json::from_str::<Out>(&out).context("lsblk")?.blockdevices)
}

fn unmount(dir: &Path) {
    let _ = run("umount", &[&dir.to_string_lossy()]);
}

/// Platten, auf die eine Wiederherstellung schreiben darf.
pub fn disks() -> Result<Vec<Disk>> {
    let usable = |b: &Block| b.is_disk() && b.tran != "usb" && !["1", "true"].contains(&&*text(&b.rm));
    Ok(blocks()?.into_iter().enumerate().filter(|(_, b)| usable(b)).map(|(i, b)| as_disk(i, b)).collect())
}

pub fn as_disk(number: usize, b: Block) -> Disk {
    Disk { number, size: b.bytes(), serial: b.serial.trim().into(), model: b.model.trim().into(), name: b.path.clone(), path: b.path }
}

/// Sucht auf allen Platten nach einem Auftrag. Der im neuen Gast heißt anders
/// als der, den ein laufendes System für den Neustart ablegt.
pub fn find_ticket() -> Option<super::Ticket> {
    let dir = Path::new("/run/bastion-probe");
    let _ = run("vgchange", &["-ay"]);
    let found = blocks().ok()?.iter().flat_map(Block::all).find_map(|b| {
        if !b.mount(dir) {
            return None;
        }
        let read = |p: &&str| -> Option<super::Ticket> {
            let t: super::Ticket = serde_json::from_slice(&fs::read(dir.join(p)).ok()?).ok()?;
            (t.image_vm == (*p == "bastion-vm.json")).then_some(t)
        };
        let t = ["bastion-vm.json", "bastion/ticket.json", "boot/bastion/ticket.json"].iter().find_map(read);
        unmount(dir);
        t
    });
    release();
    found
}

const MEDIA: &str = "/run/bastion-media";

/// Gibt die Platten mit Exportdateien frei: Als Ziel müssen sie beschreibbar
/// sein.
pub fn release_exports() {
    fs::read_dir(MEDIA).into_iter().flatten().flatten().for_each(|d| unmount(&d.path()));
}

/// Sucht auf allen Platten nach Exportdateien. Wo welche liegen, bleibt das
/// Dateisystem zum Lesen eingehängt.
pub fn find_exports() -> Vec<super::Export> {
    let mut out = vec![];
    for b in blocks().unwrap_or_default().iter().flat_map(Block::all) {
        let dir = Path::new(MEDIA).join(Path::new(&b.path).file_name().unwrap_or_default());
        unmount(&dir); // vom letzten Mal
        if !b.mount(&dir) {
            continue;
        }
        let files = super::exports_in(&dir);
        if files.is_empty() {
            unmount(&dir);
            continue;
        }
        // Die Platten darunter, bei LVM oder RAID auch mehrere
        let below = run("lsblk", &["-snrp", "-o", "PATH,TYPE", &b.path]).unwrap_or_default();
        let disks = disks_below(&below);
        out.extend(files.into_iter().map(|(path, size)| super::Export { path, size, disks: disks.clone() }));
    }
    out
}

fn disks_below(lsblk: &str) -> Vec<String> {
    let fields = lsblk.lines().filter_map(|l| l.split_once(' '));
    fields.filter(|(_, t)| ["disk", "rom"].contains(&t.trim())).map(|(p, _)| p.into()).collect()
}

/// Schreibt in den Ordner des Agents im neuen System. Auf NTFS bekommt die
/// Datei die Rechte der Konfiguration, die dort schon liegt.
pub fn write_private(p: &Path, b: &[u8]) -> Result<()> {
    let like = p.with_file_name("agent.json");
    let acl = acl(&like);
    crate::system::write_private(p, b)?;
    set_acl(p, &acl)
}

const ACL: &str = "system.ntfs_acl";

/// Rechte einer Datei auf NTFS, leer ohne.
fn acl(p: &Path) -> Vec<u8> {
    let mut acl = vec![0; 64 << 10];
    let n = rustix::fs::getxattr(p, ACL, &mut acl).unwrap_or(0);
    acl.truncate(n);
    acl
}

fn set_acl(p: &Path, acl: &[u8]) -> Result<()> {
    if !acl.is_empty() {
        rustix::fs::setxattr(p, ACL, acl, rustix::fs::XattrFlags::empty())?;
    }
    Ok(())
}

/// Kann dieses Rettungssystem das zurückspielen? Vor dem Löschen gefragt.
pub fn supports(os: &str) -> Result<()> {
    if os == "windows" {
        let has = |p: &str| ["/usr/sbin", "/usr/bin", "/sbin", "/bin"].iter().any(|d| Path::new(d).join(p).exists());
        ensure!(has("mkfs.ntfs") && has("mount.ntfs-3g"), "dieses Rettungssystem ist zu alt für Windows. Bitte neu herunterladen");
    }
    ensure!(["linux", "windows"].contains(&os), "{os} wird nicht unterstützt");
    Ok(())
}

// ---------- Partitionieren ----------

fn part_path(disk: &str, n: usize) -> String {
    let p = if disk.ends_with(|c: char| c.is_ascii_digit()) { "p" } else { "" };
    format!("{disk}{p}{n}")
}

fn part_type(p: &Partition, gpt: bool, windows: bool) -> &str {
    if windows {
        return match (&*p.role, gpt) {
            _ if gpt && p.typ.contains('-') => &p.typ,
            ("esp", true) => "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
            ("msr", true) => "e3c9e316-0b5c-4db8-817d-f92df00215ae",
            ("recovery", true) => "de94bba4-06d1-4d40-a16a-bfd50179d6ac",
            (_, true) => "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7",
            ("recovery", false) => "27",
            (_, false) => "7",
        };
    }
    if !p.typ.is_empty() && gpt == p.typ.contains('-') {
        return &p.typ;
    }
    match (&*p.role, gpt) {
        ("esp", true) => "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
        ("esp", false) => "ef",
        ("biosboot", _) => "21686148-6449-6e6f-744e-656564454649",
        ("swap", true) => "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f",
        ("swap", false) => "82",
        ("lvm", true) => "e6d6d379-f507-44c2-a23c-238f2a3df928",
        ("lvm", false) => "8e",
        (_, true) => "0fc63daf-8483-4772-8e79-3d69d8477de4",
        (_, false) => "83",
    }
}

/// Eine Platte mit ihrer neuen Aufteilung.
pub struct Job<'a> {
    pub disk: &'a Disk,
    pub source: &'a layout::Disk,
    pub plan: Vec<Planned<'a>>,
}

impl Job<'_> {
    /// Von dieser Partition startet Windows.
    fn start(&self) -> Option<usize> {
        let at = |role: &str| self.plan.iter().position(|p| p.source.role == role);
        at("esp").or_else(|| at("boot")).or_else(|| at("system"))
    }
}

struct Volume<'a> {
    dev: String,
    part: &'a Partition,
    label: &'a str,
}

fn format<'a>(job: &'a Job, windows: bool) -> Result<Vec<Volume<'a>>> {
    super::save::lock(); // ein gesichertes Windows kann noch entsperrt sein
    let (gpt, dev) = (job.source.style == "gpt", &*job.disk.path);
    let (mut table, mut start) = (format!("label: {}\n", if gpt { "gpt" } else { "dos" }), 2048);
    let active = if windows { job.start() } else { None };
    for (i, p) in job.plan.iter().enumerate() {
        let boot = if !gpt && if windows { active == Some(i) } else { p.source.active } { ", bootable" } else { "" };
        // Windows gibt der Wiederherstellungspartition sonst einen Buchstaben
        let hidden = if windows && gpt && p.source.role == "recovery" { ", attrs=\"RequiredPartition GUID:63\"" } else { "" };
        table += &format!("start={start}, size={}, type={}{boot}{hidden}\n", p.size / 512, part_type(p.source, gpt, windows));
        start += p.size / 512;
    }
    write_table(dev, &table, job.plan.len())?;

    let mut out = vec![];
    for (i, p) in job.plan.iter().enumerate() {
        let (dev, part) = (part_path(dev, i + 1), p.source);
        match &*part.role {
            "biosboot" | "msr" => {}
            "lvm" => {
                run("pvcreate", &["-ff", "-y", &dev])?;
                run("vgcreate", &["-y", &part.vg, &dev])?;
                for lv in part.plan(p.size)? {
                    let size = format!("{}m", lv.size >> 20);
                    run("lvcreate", &["-y", "-W", "y", "-n", &lv.source.label, "-L", &size, &part.vg])?;
                    // `label` ist hier der Name des logischen Laufwerks
                    out.push(Volume { dev: format!("/dev/{}/{}", part.vg, lv.source.label), part: lv.source, label: "" });
                }
            }
            _ => out.push(Volume { dev, part, label: &part.label }),
        }
    }
    if windows {
        for v in &out {
            match &*v.part.role {
                "esp" => mkfs(&v.dev, "vfat", "", "SYSTEM")?,
                "boot" if v.label.is_empty() => mkfs(&v.dev, "ntfs", "", "System-reserviert")?,
                _ => mkfs(&v.dev, "ntfs", "", v.label)?,
            }
        }
        return Ok(out);
    }
    for v in out.iter().filter(|v| !v.part.fs.is_empty()) {
        mkfs(&v.dev, &v.part.fs, &v.part.uuid, v.label)?;
    }
    Ok(out)
}

fn write_table(dev: &str, table: &str, parts: usize) -> Result<()> {
    let mut c = Command::new("sfdisk")
        .args(["--no-reread", "-f", dev])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    c.stdin.take().context("sfdisk")?.write_all(table.as_bytes())?;
    let out = c.wait_with_output()?;
    ensure!(out.status.success(), "sfdisk: {}", String::from_utf8_lossy(&out.stderr).trim());
    let _ = run("partprobe", &[dev]);
    let last = part_path(dev, parts);
    for _ in 0..50 {
        let _ = run("udevadm", &["settle"]);
        if Path::new(&last).exists() {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(())
}

/// Leert eine Platte und macht daraus ein Laufwerk für Sicherungen, das auch
/// Windows lesen kann.
pub fn format_target(d: &Disk) -> Result<String> {
    // Eine alte Volume-Gruppe darauf hielte die Platte fest
    let all = tree()?;
    ensure!(!all.iter().any(|b| b.path == d.path && b.in_use()), "{} ist in Benutzung", d.path);
    for b in all.iter().filter(|b| b.path == d.path).flat_map(Block::all).filter(|b| b.kind == "lvm") {
        run("lvchange", &["-an", &b.path])?;
    }
    // Ohne `-f`: Was noch benutzt wird, bleibt
    let parts = all.iter().filter(|b| b.path == d.path).flat_map(Block::all).filter(|b| b.kind == "part");
    for p in parts.map(|b| &*b.path).chain([&*d.path]) {
        run("wipefs", &["-a", p])?;
    }
    write_table(&d.path, "label: gpt\nstart=2048, type=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7\n", 1)?;
    let dev = part_path(&d.path, 1);
    run("mkfs.exfat", &["-L", "Backup", &dev])?;
    let _ = run("udevadm", &["settle"]);
    Ok(dev)
}

/// Eingehängte Laufwerke des neuen Systems.
pub struct Mounts {
    /// Volume in der Sicherung → Ordner
    pub dirs: HashMap<String, PathBuf>,
    order: Vec<PathBuf>,
    /// Geräte mit NTFS
    ntfs: Vec<String>,
    /// Volume in der Sicherung → Gerät
    devices: BTreeMap<String, String>,
    /// Partition, von der ein Windows startet: EFI, „System-reserviert“ oder
    /// Windows selbst.
    boot: Option<PathBuf>,
}

impl Drop for Mounts {
    fn drop(&mut self) {
        self.order.iter().rev().for_each(|d| _ = run("umount", &["-l", &d.to_string_lossy()]));
        // Misslingt es, startet Windows trotzdem und korrigiert es selbst
        self.ntfs.iter().for_each(|d| _ = complete_indexes(Path::new(d)));
    }
}

/// Reichte eine Volume-Gruppe über mehrere Platten, liegt auf einer, die bleiben
/// soll, noch ein Teil davon. Zwei mit demselben Namen gehen nicht, und das muss
/// auffallen, solange noch nichts gelöscht ist.
pub fn check_rest(jobs: &[Job]) -> Result<()> {
    let new: BTreeSet<_> = jobs.iter().flat_map(|j| &j.plan).map(|p| &*p.source.vg).filter(|vg| !vg.is_empty()).collect();
    if new.is_empty() {
        return Ok(());
    }
    // Fehlt eine Platte ganz, heißt sie hier `[unknown]`
    let pvs = run("pvs", &["--noheadings", "--separator", "|", "-o", "pv_name,vg_name"]).unwrap_or_default();
    for (pv, vg) in pvs.lines().filter_map(|l| l.trim().split_once('|')).filter(|(pv, vg)| pv.starts_with('/') && new.contains(vg)) {
        let below = disks_below(&run("lsblk", &["-snrp", "-o", "PATH,TYPE", pv])?);
        ensure!(
            below.iter().all(|d| jobs.iter().any(|j| j.disk.path == *d)),
            "auf {pv} liegt noch ein Teil der alten Volume-Gruppe {vg}, die im Backup vollständig enthalten ist. \
             Diese Platte bitte abziehen oder leeren und neu starten"
        );
    }
    Ok(())
}

/// Richtet die Platten ein und hängt alles ein, was in der Sicherung ist.
pub fn partition(jobs: &[Job], os: &str) -> Result<Mounts> {
    let windows = os == "windows";
    let fits = |j: &Job| j.source.style == "gpt" || j.plan.len() <= 4;
    ensure!(jobs.iter().all(fits), "MBR mit mehr als 4 Partitionen wird nicht unterstützt");
    release();
    // Zuerst alle leeren: Eine alte Volume-Gruppe auf der zweiten Platte kann
    // so heißen wie die neue auf der ersten
    for j in jobs {
        let _ = run("wipefs", &["-a", "-f", &j.disk.path]);
        let _ = run("partprobe", &[&j.disk.path]);
    }
    let mut vols: Vec<_> = jobs.iter().map(|j| format(j, windows)).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect();
    let mut m = Mounts { dirs: HashMap::new(), order: vec![], ntfs: vec![], devices: BTreeMap::new(), boot: None };
    if windows {
        let start = jobs[0].start().map(|i| part_path(&jobs[0].disk.path, i + 1));
        for (i, v) in vols.iter().enumerate().filter(|(_, v)| !v.part.volume.is_empty() || ["esp", "boot"].contains(&&*v.part.role)) {
            let dir = Path::new(ROOT).join(i.to_string());
            fs::create_dir_all(&dir)?;
            let esp = v.part.role == "esp";
            // Datenströme heißen dann wie unter Windows `datei:name`
            if esp {
                run("mount", &["-t", "vfat", &v.dev, &dir.to_string_lossy()])?;
            } else {
                mount_ntfs(&v.dev, &dir)?;
            }
            m.order.push(dir.clone());
            if !esp {
                m.ntfs.push(v.dev.clone());
            }
            if start.as_ref() == Some(&v.dev) {
                m.boot = Some(dir.clone());
            }
            if !v.part.volume.is_empty() {
                m.devices.insert(v.part.volume.clone(), v.dev.clone());
                m.dirs.insert(v.part.volume.clone(), dir);
            }
        }
        return Ok(m);
    }
    // `/` vor `/boot`, auch wenn sie auf verschiedenen Platten liegen
    vols.retain(|v| !v.part.volume.is_empty() && v.part.fs != "swap");
    vols.sort_by_key(|v| v.part.volume.len());
    for v in vols {
        let dir = Path::new(ROOT).join(v.part.volume.trim_start_matches('/'));
        fs::create_dir_all(&dir)?;
        run("mount", &[&v.dev, &dir.to_string_lossy()])?;
        m.order.push(dir.clone());
        m.dirs.insert(v.part.volume.clone(), dir);
    }
    Ok(m)
}

/// Datenströme heißen dann wie unter Windows `datei:name`.
fn mount_ntfs(dev: &str, dir: &Path) -> Result<()> {
    run("mount", &["-t", "ntfs-3g", "-o", "rw,noatime,big_writes,streams_interface=windows", dev, &dir.to_string_lossy()]).map(drop)
}

/// Füllt ein NTFS, solange es nicht eingehängt ist.
struct Direct {
    to: Fresh,
    dev: String,
    dir: PathBuf,
}

impl Sink for Direct {
    fn write(&mut self, n: &Node, content: &mut dyn FnMut(&mut dyn Content) -> Result<()>) -> Result<()> {
        self.to.write(n, content)
    }

    fn close(&mut self) -> Result<()> {
        self.to.build()?;
        mount_ntfs(&self.dev, &self.dir)
    }
}

/// So viel Arbeitsspeicher braucht `Fresh` höchstens für eine Datei.
const PER_FILE: u64 = 3 << 10;

/// Reicht der Arbeitsspeicher für die Verzeichnisse? Die Hälfte bleibt frei.
fn room(files: i64) -> bool {
    files.max(0) as u64 * PER_FILE < free_memory() / 2
}

fn free_memory() -> u64 {
    let text = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let free = text.lines().find_map(|l| l.strip_prefix("MemAvailable:")?.split_whitespace().next()?.parse::<u64>().ok());
    free.unwrap_or(0) << 10
}

/// Lässt den Kernel so große Aufträge an die Platte geben, wie sie annimmt.
/// Auf Festplatten und VMFS zählt das am meisten. Klappt es nicht, wird es nur
/// langsamer.
fn large_pieces(dev: &str) {
    let _ = fs::write("/sys/kernel/mm/transparent_hugepage/enabled", "always");
    let name = dev.rsplit('/').next().unwrap_or_default();
    let Ok(part) = fs::canonicalize(format!("/sys/class/block/{name}")) else { return };
    for queue in [part.join("queue"), part.join("../queue")] {
        if let Ok(most) = fs::read_to_string(queue.join("max_hw_sectors_kb")) {
            let most = most.trim().parse::<u32>().unwrap_or(0).min(4096);
            let _ = fs::write(queue.join("max_sectors_kb"), most.to_string());
        }
    }
}

impl Mounts {
    /// Der schnelle Weg geht an `ntfs-3g` vorbei. Passt dafür etwas nicht,
    /// bleibt es beim eingehängten Laufwerk.
    pub fn sink(&self, dir: &Path, os: &str, v: &Saved, rep: &Report) -> Result<Box<dyn Sink>> {
        let dev = self.devices.get(&v.key).filter(|_| os == "windows" && v.fs.eq_ignore_ascii_case("ntfs"));
        if let Some(dev) = dev.filter(|_| room(v.files)) {
            run("umount", &[&dir.to_string_lossy()])?;
            large_pieces(dev);
            match Fresh::new(Path::new(dev)) {
                Ok(to) => return Ok(Box::new(Direct { to, dev: dev.clone(), dir: dir.into() })),
                Err(e) => say!(rep, "{} wird über ntfs-3g geschrieben: {e:#}", v.key),
            }
            mount_ntfs(dev, dir)?;
        }
        restore::whole(dir, os, &v.fs)
    }

    /// Bis dahin gibt es die letzten Dateien nur im Arbeitsspeicher.
    pub fn flush(&self) -> Result<()> {
        self.dirs
            .iter()
            .map(|(name, dir)| (&**name, dir))
            .chain(self.boot.iter().map(|d| ("Startpartition", d)))
            .try_for_each(|(name, dir)| syncfs(File::open(dir)?).with_context(|| format!("{name} nicht vollständig geschrieben")))
    }

    /// Ordner mit der Konfiguration des Agents im neuen System.
    pub fn agent_dir(&self, d: &layout::Disk) -> Option<PathBuf> {
        if self.boot.is_some() {
            let v = &d.partitions.iter().find(|p| p.role == "system")?.volume;
            return Some(self.dirs.get(v)?.join("ProgramData/Bastion"));
        }
        Some(self.dirs.get("/")?.join("etc/bastion"))
    }
}

// ---------- Startfähig machen ----------

fn in_target(cmd: &[&str]) -> Result<()> {
    run("chroot", &[&[ROOT], cmd].concat()).map(drop)
}

/// Das erste dieser Programme im neuen System.
fn have<'a>(names: &[&'a str]) -> Option<&'a str> {
    let there = |n: &str| ["usr/sbin", "usr/bin", "sbin", "bin"].iter().any(|d| Path::new(ROOT).join(d).join(n).exists());
    names.iter().copied().find(|n| there(n))
}

/// Startprogramm der Distribution auf der EFI-Partition: Ordner und Pfad für
/// die Firmware.
fn shim(efi: &str) -> Option<String> {
    let dirs = fs::read_dir(Path::new(ROOT).join(efi.trim_start_matches('/')).join("EFI")).ok()?;
    let one = dirs.flatten().find(|d| d.path().join("shimx64.efi").exists())?;
    Some(format!("\\EFI\\{}\\shimx64.efi", one.file_name().to_string_lossy()))
}

/// `job` ist die Platte mit dem System.
pub fn make_bootable(job: &Job, m: &mut Mounts, rep: &Report, snap: &Snapshot, machine: &Machine) -> Result<()> {
    if snap.os == "windows" {
        return winboot::make_bootable(job, m, rep, snap);
    }
    ensure!(m.dirs.contains_key("/"), "Root-Dateisystem nicht eingehängt");
    fix_fstab(machine, &m.dirs).context("/etc/fstab anpassen")?;
    make_swap(rep);
    for d in ["dev", "proc", "sys", "run"] {
        let dir = Path::new(ROOT).join(d);
        fs::create_dir_all(&dir)?;
        if run("mount", &["--rbind", &format!("/{d}"), &dir.to_string_lossy()]).is_ok() {
            m.order.push(dir);
        }
    }
    let mut steps = vec![];
    let grub = have(&["grub-install", "grub2-install"]);
    if uefi() {
        let efi = if m.dirs.contains_key("/efi") { "/efi" } else { "/boot/efi" };
        if grub == Some("grub-install") {
            steps.push(in_target(&["grub-install", "--target=x86_64-efi", &format!("--efi-directory={efi}"), "--recheck"]));
        } else if let Some(loader) = shim(efi) {
            let n = job.plan.iter().position(|p| p.source.role == "esp").unwrap_or(0) + 1;
            let args = ["-c", "-d", &job.disk.path, "-p", &n.to_string(), "-L", &snap.hostname, "-l", &loader];
            steps.push(run("efibootmgr", &args).map(drop));
        }
    } else if let Some(g) = grub {
        steps.push(in_target(&[g, "--target=i386-pc", "--recheck", &job.disk.path]));
    }
    match have(&["update-initramfs", "dracut"]) {
        Some("dracut") => steps.push(in_target(&["dracut", "-f", "--regenerate-all"])),
        Some(u) => steps.push(in_target(&[u, "-u", "-k", "all"])),
        None => {}
    }
    match have(&["update-grub", "grub2-mkconfig"]) {
        Some("update-grub") => steps.push(in_target(&["update-grub"])),
        Some(g) => steps.push(in_target(&[g, "-o", "/boot/grub2/grub.cfg"])),
        None => {}
    }
    let bad: Vec<_> = steps.into_iter().filter_map(Result::err).map(|e| format!("{e:#}")).collect();
    ensure!(bad.is_empty(), "{}", bad.join("; "));
    Ok(())
}

/// Treiber für die virtuelle Hardware der neuen VM.
pub fn prepare_guest(kind: &str, m: &Mounts, d: &layout::Disk) -> Result<()> {
    if m.boot.is_some() {
        let v = &d.partitions.iter().find(|p| p.role == "system").context("keine Systempartition im Plan")?.volume;
        return winboot::prepare_guest(kind, m.dirs.get(v).context("Windows nicht eingehängt")?);
    }
    ensure!(
        have(&["grub-install", "grub2-install"]).is_some() || uefi() && shim("/boot/efi").is_some(),
        "kein unterstützter Bootloader im Image"
    );
    let (name, mods) = match kind {
        "proxmox" => ("proxmox", ["virtio_pci", "virtio_scsi", "virtio_blk", "virtio_net", "ahci", "sd_mod"].as_slice()),
        "vmware" => ("vmware", ["ahci", "sd_mod"].as_slice()),
        _ => ("hyperv", ["hv_vmbus", "hv_storvsc", "hv_netvsc"].as_slice()),
    };
    let etc = Path::new(ROOT).join("etc");
    match have(&["update-initramfs", "dracut"]) {
        Some("dracut") => {
            fs::create_dir_all(etc.join("dracut.conf.d"))?;
            let line = format!("add_drivers+=\" {} \"\n", mods.join(" "));
            fs::write(etc.join(format!("dracut.conf.d/90-bastion-{name}.conf")), line)?;
        }
        Some(_) => {
            let mut f = OpenOptions::new().create(true).append(true).open(etc.join("initramfs-tools/modules"))?;
            f.write_all(format!("\n{}\n", mods.join("\n")).as_bytes())?;
        }
        None => bail!("initramfs kann nicht für die neue VM vorbereitet werden"),
    }
    Ok(())
}

/// Die neuen Partitionen haben andere Kennungen und keine Namen. Die der
/// Dateisysteme bleiben gleich. Was nicht mit zurückkam, darf den Start nicht
/// aufhalten: Sonst endet er im Notfallmodus.
fn fix_fstab(m: &Machine, dirs: &HashMap<String, PathBuf>) -> Result<()> {
    let path = Path::new(ROOT).join("etc/fstab");
    let Ok(old) = fs::read_to_string(&path) else { return Ok(()) };
    let parts: Vec<_> = m.disks.iter().flat_map(|d| &d.partitions).flat_map(Partition::all).filter(|p| !p.volume.is_empty()).collect();
    let ids = parts.iter().filter(|p| !p.uuid.is_empty() && p.fs != "swap").map(|p| (&*p.volume, &*p.uuid)).collect();
    // Abgewählte Laufwerke haben nur noch ihren alten Ort
    let all = m.disks.iter().flat_map(|d| &d.partitions).flat_map(Partition::all);
    let missing = all.map(|p| if p.volume.is_empty() { &*p.mount } else { &*p.volume });
    let missing = missing.chain(m.missing.iter().map(String::as_str)).filter(|v| v.starts_with('/') && !dirs.contains_key(*v)).collect();
    let new = rewrite_fstab(&old, &ids, &missing);
    if new != old {
        fs::write(path, new)?;
    }
    Ok(())
}

/// Auslagerungsdateien aus der fstab. Sie fehlen in jedem Backup.
fn swap_files(fstab: &str) -> Vec<&str> {
    let file = |l| {
        let f: Vec<_> = str::split_whitespace(l).collect();
        let [what, _, "swap", ..] = f[..] else { return None };
        (what.starts_with('/') && !what.starts_with("/dev/") && !what.split('/').any(|p| p == "..")).then_some(what)
    };
    fstab.lines().filter_map(file).collect()
}

/// Legt sie neu an, sonst meldet das System bei jedem Start einen Fehler. Die
/// alte Größe kennt das Backup nicht.
fn make_swap(rep: &Report) {
    let fstab = fs::read_to_string(Path::new(ROOT).join("etc/fstab")).unwrap_or_default();
    for name in swap_files(&fstab) {
        let path = Path::new(ROOT).join(name.trim_start_matches('/'));
        if path.symlink_metadata().is_ok() {
            continue;
        }
        match swap_file(&path) {
            Ok(size) => say!(rep, "Auslagerungsdatei {name} neu angelegt ({})", human(size)),
            Err(e) => {
                let _ = fs::remove_file(&path);
                say!(rep, "Warnung: Auslagerungsdatei {name} fehlt, bitte neu anlegen: {e:#}");
            }
        }
    }
}

fn swap_file(path: &Path) -> Result<i64> {
    const EXT4: u64 = 0xef53;
    const XFS: u64 = 0x5846_5342;
    let fs = statfs(path.parent().context("kein Ordner")?)?;
    // btrfs braucht dafür ein eigenes Subvolume ohne Prüfsummen
    ensure!([EXT4, XFS].contains(&(fs.f_type as u64)), "geht nur auf ext4 und xfs");
    let size = (fs.f_bavail * fs.f_bsize as u64 / 10).min(2 << 30) >> 20 << 20;
    ensure!(size >= 256 << 20, "zu wenig Platz");
    let f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    fallocate(&f, FallocateFlags::empty(), 0, size)?;
    f.sync_all()?;
    run("mkswap", &[&path.to_string_lossy()])?;
    Ok(size as i64)
}

fn rewrite_fstab(fstab: &str, ids: &BTreeMap<&str, &str>, missing: &BTreeSet<&str>) -> String {
    let line = |l: &str| {
        let f: Vec<_> = l.split_whitespace().collect();
        let [what, at, kind, ref rest @ ..] = f[..] else { return l.to_owned() };
        if what.starts_with('#') {
            return l.to_owned();
        }
        let mount = at.replace("\\040", " ");
        // Auch Namen wie `/dev/sdb` und die von Dateisystemen auf LVM gelten nicht mehr
        let old = ["PARTUUID=", "PARTLABEL=", "LABEL=", "/dev/sd", "/dev/vd", "/dev/xvd", "/dev/hd", "/dev/nvme", "/dev/mmcblk"];
        let by_part = old.iter().chain(&["/dev/disk/by-id/", "/dev/disk/by-path/", "/dev/disk/by-part"]).any(|t| what.starts_with(t));
        // Auch ein Swap kann auf der Platte gelegen haben, die fehlt
        if missing.contains(&*mount) || kind == "swap" && !missing.is_empty() {
            let options = rest.first().copied().unwrap_or("defaults");
            let options = if options.split(',').any(|o| o == "nofail") { options.into() } else { format!("{options},nofail") };
            let tail = rest.iter().skip(1).copied().collect::<Vec<_>>().join(" ");
            return format!("{}\n", format!("{what} {at} {kind} {options} {tail}").trim_end());
        }
        match ids.get(&*mount).filter(|_| by_part) {
            Some(id) => l.replacen(what, &format!("UUID={id}"), 1),
            None => l.to_owned(),
        }
    };
    fstab.split_inclusive('\n').map(line).collect()
}

pub fn check_empty(d: &Disk) -> Result<()> {
    let empty = run("wipefs", &["--noheadings", "--output", "TYPE", &d.path]).is_ok_and(|s| s.is_empty());
    ensure!(empty && d.is_virtual(), "{} ist keine leere virtuelle Festplatte", d.path);
    Ok(())
}

// ---------- Ganze Platte schreiben ----------

/// Wie leere Bereiche auf die Platte kommen.
#[derive(PartialEq)]
enum Zero {
    /// Die Platte gibt den Platz frei und garantiert Nullen.
    Punch,
    /// Verworfen, aber ohne Garantie: nachlesen und nur Reste überschreiben.
    Check,
    Write,
}

pub struct Raw<'a> {
    f: File,
    disk: &'a Disk,
    rep: &'a Report,
    zero: Zero,
}

const BLOCK: usize = 1 << 20;

impl<'a> Raw<'a> {
    /// Schlägt fehl, solange etwas auf der Platte eingehängt ist.
    pub fn open(disk: &'a Disk, rep: &'a Report) -> Result<Self> {
        release();
        let f = OpenOptions::new().read(true).write(true).custom_flags(OFlags::EXCL.bits() as i32).open(&disk.path)?;
        Ok(Self { f, disk, rep, zero: Zero::Punch })
    }

    pub fn write_at(&self, b: &[u8], at: u64) -> Result<()> {
        Ok(self.f.write_all_at(b, at)?)
    }

    pub fn zero(&mut self, mut at: u64, len: u64) -> Result<()> {
        if self.zero == Zero::Punch {
            match fallocate(&self.f, FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE, at, len) {
                Err(Errno::OPNOTSUPP | Errno::INVAL | Errno::NODEV | Errno::NOTTY) => {}
                r => return Ok(r?),
            }
            // Ab hier ist noch nichts geschrieben
            let discard = run("blkdiscard", &["-f", "-o", &at.to_string(), &self.disk.path]);
            self.zero = if discard.is_ok() { Zero::Check } else { Zero::Write };
            if self.zero == Zero::Write {
                say!(self.rep, "Datenträger kann Bereiche nicht verwerfen, schreibe Nullen");
            }
        }
        let (end, mut b) = (at + len, vec![0; BLOCK]);
        while at < end {
            let b = &mut b[..(end - at).min(BLOCK as u64) as usize];
            if self.zero == Zero::Check {
                self.f.read_exact_at(b, at)?;
            }
            if self.zero == Zero::Write || b.iter().any(|b| *b != 0) {
                b.fill(0);
                self.f.write_all_at(b, at)?;
            }
            at += b.len() as u64;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        self.f.sync_all()?;
        let mut b = [0; 8];
        let gpt = [512, 4096].iter().any(|o| self.f.read_exact_at(&mut b, *o).is_ok() && &b == b"EFI PART");
        drop(self.f);
        // Die zweite Tabelle gehört ans Ende der größeren Platte. Eine
        // MBR-Platte würde sgdisk umwandeln.
        if gpt {
            let _ = run("sgdisk", &["-e", &self.disk.path]);
        }
        let _ = run("partprobe", &[&self.disk.path]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fstab() {
        let ids = BTreeMap::from([("/", "0b1c"), ("/boot/efi", "A1B2-C3D4"), ("/daten", "x")]);
        let old = "# /etc/fstab\nPARTUUID=f906 / ext4 rw,discard 0 1\nPARTUUID=083b /boot/efi vfat umask=077 0 2\n\
                   LABEL=daten /daten ext4 nofail 0 2\nPARTLABEL=swap none swap sw 0 0\n";
        let new = "# /etc/fstab\nUUID=0b1c / ext4 rw,discard 0 1\nUUID=A1B2-C3D4 /boot/efi vfat umask=077 0 2\n\
                   UUID=x /daten ext4 nofail 0 2\nPARTLABEL=swap none swap sw 0 0\n";
        assert_eq!(rewrite_fstab(old, &ids, &BTreeSet::new()), new);
        let new = "# /etc/fstab\nUUID=0b1c / ext4 rw,discard 0 1\nPARTUUID=083b /boot/efi vfat umask=077,nofail 0 2\n\
                   LABEL=daten /daten ext4 nofail 0 2\nPARTLABEL=swap none swap sw,nofail 0 0\n";
        assert_eq!(rewrite_fstab(old, &ids, &BTreeSet::from(["/boot/efi", "/daten"])), new);
    }

    #[test]
    fn swap_in_fstab() {
        let fstab = "/swap.img\tnone\tswap\tsw\t0\t0\n#/alt none swap sw 0 0\n/dev/sda3 none swap sw 0 0\n\
                     UUID=1 / ext4 defaults 0 1\n/a/../b none swap sw 0 0\n/var/swapfile none swap defaults\n";
        assert_eq!(swap_files(fstab), ["/swap.img", "/var/swapfile"]);
    }

    #[test]
    fn names() {
        assert_eq!((part_path("/dev/sda", 2), part_path("/dev/nvme0n1", 2)), ("/dev/sda2".into(), "/dev/nvme0n1p2".into()));
        assert_eq!(disks_below("/dev/vg-a lvm\n/dev/sda2 part\n/dev/sda disk\n/dev/sdb disk\n"), ["/dev/sda", "/dev/sdb"]);
    }

    /// Eine Datei statt einer Platte: Löcher lassen sich ausstanzen.
    #[test]
    fn raw() {
        let path = std::env::temp_dir().join(format!("bastion-raw-{}", std::process::id()));
        fs::write(&path, vec![7; 3 * BLOCK]).unwrap();
        let disk = Disk { path: path.to_string_lossy().into(), size: 3 * BLOCK as i64, ..Disk::default() };
        let rep = Report::new(0, crate::report::Log::to(|_| ()));
        for zero in [Zero::Punch, Zero::Check, Zero::Write] {
            let f = OpenOptions::new().read(true).write(true).open(&path).unwrap();
            f.write_all_at(&vec![7; 3 * BLOCK], 0).unwrap();
            let mut r = Raw { f, disk: &disk, rep: &rep, zero };
            r.zero(BLOCK as u64 - 5, BLOCK as u64 + 10).unwrap();
            let b = fs::read(&path).unwrap();
            assert!(b.iter().enumerate().all(|(i, b)| *b == if (BLOCK - 5..2 * BLOCK + 5).contains(&i) { 0 } else { 7 }));
        }
        fs::remove_file(path).unwrap();
    }
}
