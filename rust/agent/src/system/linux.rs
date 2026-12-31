//! Linux: Platten, Snapshots und Dienst.

use super::{Nic, first_ok, home, run};
use crate::proxmox::Proxmox;
use crate::target::Hypervisor;
use anyhow::{Context, Result, bail, ensure};
use bastion_core::human;
use bastion_core::layout::{Disk, Machine, Partition};
use bastion_core::model::nullable;
use nix::net::if_::InterfaceFlags;
use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcsetattr};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Programme laufen ohne eigenes Fenster.
pub fn quiet(c: &mut Command) -> &mut Command {
    c
}

/// Ausgabe eines Programms als Text.
pub fn output(b: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(b)
}

/// Neue Dateien bekommen genau die Rechte, die der Agent nennt.
pub fn keep_modes() {
    rustix::process::umask(rustix::fs::Mode::empty());
}

/// Lässt anderen Programmen den Vortritt. Hier regelt das der Dienst.
pub fn low_priority(_: bool) {}

pub fn hypervisor() -> Option<Box<dyn Hypervisor>> {
    Some(Box::new(Proxmox::here()?))
}

/// Der wirkliche Pfad, ohne Verknüpfungen.
pub fn canonical(p: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(p)
}

/// Legt einen Ordner an, in den nur der Administrator kommt.
pub fn private_dir(p: &Path) -> Result<()> {
    fs::create_dir_all(p)?;
    Ok(fs::set_permissions(p, PermissionsExt::from_mode(0o700))?)
}

/// Neue Dateien sind nur für den Administrator lesbar.
pub fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    o.mode(0o600)
}

/// Neue Dateien sind ausführbar.
pub fn executable(o: &mut OpenOptions) -> &mut OpenOptions {
    o.mode(0o755)
}

/// Zeigt nicht, was getippt wird, bis `Hidden` wegfällt.
pub struct Hidden(Termios);

impl Hidden {
    pub fn new() -> Result<Self> {
        let old = tcgetattr(io::stdin())?;
        let mut t = old.clone();
        t.local_modes &= !LocalModes::ECHO;
        tcsetattr(io::stdin(), OptionalActions::Flush, &t)?;
        Ok(Self(old))
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        let _ = tcsetattr(io::stdin(), OptionalActions::Flush, &self.0);
    }
}

pub fn hostname() -> String {
    rustix::system::uname().nodename().to_string_lossy().into_owned()
}

pub fn nics() -> Vec<Nic> {
    let mut out: Vec<Nic> = vec![];
    for a in nix::ifaddrs::getifaddrs().into_iter().flatten() {
        if a.flags.contains(InterfaceFlags::IFF_LOOPBACK) || !a.flags.contains(InterfaceFlags::IFF_UP) {
            continue;
        }
        let at = out.iter().position(|n| n.name == a.interface_name).unwrap_or_else(|| {
            out.push(Nic { name: a.interface_name.clone(), ..Nic::default() });
            out.len() - 1
        });
        let Some(addr) = a.address else { continue };
        if let Some(l) = addr.as_link_addr() {
            let mac = l.addr().filter(|m| *m != [0; 6]);
            out[at].mac = mac.map(|m| m.map(|b| format!("{b:02x}")).join(":")).unwrap_or_default();
        } else if let Some(v4) = addr.as_sockaddr_in() {
            let bits = a.netmask.and_then(|m| Some(u32::from(m.as_sockaddr_in()?.ip()).count_ones())).unwrap_or(32);
            if !v4.ip().is_link_local() {
                out[at].ips.push((v4.ip().into(), bits));
            }
        } else if let Some(v6) = addr.as_sockaddr_in6() {
            let bits = a.netmask.and_then(|m| Some(u128::from(m.as_sockaddr_in6()?.ip()).count_ones())).unwrap_or(128);
            if !v6.ip().is_unicast_link_local() {
                out[at].ips.push((v6.ip().into(), bits));
            }
        }
    }
    out
}

/// Schreibt eine Datei, die nur der Administrator lesen darf. Sie ist
/// immer ganz da: Ein Abbruch lässt die alte stehen.
pub fn write_private(p: &std::path::Path, b: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(d) = p.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    let tmp = p.with_extension("neu");
    let _ = std::fs::remove_file(&tmp);
    let mut f =
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).with_context(|| tmp.display().to_string())?;
    f.write_all(b)?;
    f.sync_all()?;
    Ok(std::fs::rename(&tmp, p)?)
}

const ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const BIOS_BOOT: &str = "21686148-6449-6e6f-744e-656564454649";
const SWAP: &str = "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f";
const LVM: &str = "e6d6d379-f507-44c2-a23c-238f2a3df928";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Block {
    #[serde(deserialize_with = "nullable")]
    name: String,
    #[serde(deserialize_with = "nullable")]
    path: String,
    #[serde(rename = "type", deserialize_with = "nullable")]
    typ: String,
    #[serde(deserialize_with = "number")]
    size: i64,
    #[serde(deserialize_with = "nullable")]
    fstype: String,
    #[serde(deserialize_with = "nullable")]
    uuid: String,
    #[serde(deserialize_with = "nullable")]
    label: String,
    #[serde(deserialize_with = "nullable")]
    mountpoint: String,
    #[serde(deserialize_with = "nullable")]
    parttype: String,
    #[serde(deserialize_with = "nullable")]
    pttype: String,
    #[serde(deserialize_with = "nullable")]
    model: String,
    #[serde(deserialize_with = "nullable")]
    serial: String,
    #[serde(deserialize_with = "number")]
    fsused: i64,
    #[serde(deserialize_with = "number")]
    rm: i64,
    #[serde(deserialize_with = "nullable")]
    tran: String,
    #[serde(deserialize_with = "nullable")]
    children: Vec<Block>,
}

/// `lsblk` schreibt Zahlen je nach Version auch als Text.
fn number<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::Bool(b) => b.into(),
        Value::String(s) => s.parse().unwrap_or(0),
        _ => 0,
    })
}

pub fn sys(name: &str, what: &str) -> i64 {
    fs::read_to_string(format!("/sys/class/block/{name}/{what}")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

fn role(b: &Block) -> &'static str {
    match (&*b.parttype.to_lowercase(), &*b.mountpoint, &*b.fstype) {
        (ESP | "0xef", ..) | (_, "/boot/efi" | "/efi", _) => "esp",
        (BIOS_BOOT, ..) => "biosboot",
        (SWAP | "0x82", ..) | (.., "swap") => "swap",
        (LVM | "0x8e", ..) | (.., "LVM2_member") => "lvm",
        (_, "/", _) => "system",
        (_, "/boot", _) => "boot",
        (_, "", _) => "other",
        _ => "data",
    }
}

fn partition(b: &Block) -> Partition {
    let saved = !b.mountpoint.is_empty() && ["ext2", "ext3", "ext4", "xfs", "btrfs", "vfat"].contains(&&*b.fstype);
    Partition {
        number: sys(&b.name, "partition"),
        offset: sys(&b.name, "start") * 512,
        size: b.size,
        typ: b.parttype.to_lowercase(),
        role: role(b).into(),
        fs: b.fstype.clone(),
        label: b.label.clone(),
        uuid: b.uuid.clone(),
        mount: b.mountpoint.clone(),
        used: b.fsused,
        volume: if saved { b.mountpoint.clone() } else { String::new() },
        ..Partition::default()
    }
}

/// Platten, Partitionen und LVM dieses Rechners.
pub fn layout() -> Result<Machine> {
    let mut m = layout_with(None)?;
    subvolumes(&mut m, &run("findmnt", &["-rn", "-t", "btrfs", "-o", "UUID,FSROOT,TARGET"]).unwrap_or_default());
    Ok(m)
}

/// lsblk nennt zu einem btrfs nur einen seiner Einhängepunkte. Gesichert wird
/// das Subvolume mit dem System, die anderen sollen nicht unbemerkt fehlen.
fn subvolumes(m: &mut Machine, findmnt: &str) {
    let all: Vec<[&str; 3]> = findmnt.lines().filter_map(|l| l.split_whitespace().collect::<Vec<_>>().try_into().ok()).collect();
    let mut check = |p: &mut Partition| {
        let here: Vec<_> = all.iter().filter(|[uuid, ..]| !p.uuid.is_empty() && *uuid == p.uuid).collect();
        if here.iter().any(|m| m[2] == "/") && p.mount != "/" {
            (p.mount, p.volume, p.role) = ("/".into(), "/".into(), "system".into());
        }
        let main = here.iter().find(|m| m[2] == p.mount).map(|m| m[1]);
        let mut seen: Vec<_> = main.into_iter().collect();
        for [_, sub, at] in here {
            if !seen.contains(sub) && !at.contains("/.snapshots") {
                seen.push(sub);
                m.not_included.push(format!("{at} (eigenes btrfs-Subvolume)"));
                m.missing.push((*at).to_owned());
            }
        }
    };
    for d in &mut m.disks {
        for p in &mut d.partitions {
            check(p);
            p.children.iter_mut().for_each(&mut check);
        }
        d.system |= d.partitions.iter().flat_map(Partition::all).any(|p| p.mount == "/");
    }
    let saved: HashSet<_> = m.disks.iter().flat_map(|d| &d.partitions).flat_map(Partition::all).map(|p| &p.volume).collect();
    m.missing.retain(|at| !saved.contains(at));
}

/// Eine Volumegruppe auf mehreren Platten kommt ganz auf die, von der das
/// System startet: Danach gäbe es sie sonst zweimal. Auch ein btrfs auf
/// mehreren Platten steht unter jeder, gesichert wird es einmal.
fn once(m: &mut Machine) {
    let boots = |d: &Disk| d.partitions.iter().any(|p| ["esp", "biosboot", "boot"].contains(&&*p.role));
    let mut first: HashMap<String, (bool, usize, usize)> = HashMap::new();
    for (i, d) in m.disks.iter().enumerate() {
        for (k, p) in d.partitions.iter().enumerate().filter(|(_, p)| !p.vg.is_empty()) {
            let at = first.entry(p.vg.clone()).or_insert((boots(d), i, k));
            if boots(d) && !at.0 {
                *at = (true, i, k);
            }
        }
    }
    for (vg, (_, i, k)) in first {
        let here = |d: usize, n: usize| (d, n) == (i, k);
        let mut more = vec![];
        for (d, disk) in m.disks.iter_mut().enumerate() {
            for (_, p) in disk.partitions.iter_mut().enumerate().filter(|(n, p)| p.vg == vg && !here(d, *n)) {
                more.append(&mut p.children);
            }
        }
        let to = &mut m.disks[i].partitions[k].children;
        for lv in more {
            if !to.iter().any(|x| x.label == lv.label) {
                to.push(lv);
            }
        }
    }
    let mut seen = HashSet::new();
    let all = m.disks.iter_mut().flat_map(|d| &mut d.partitions);
    for p in all.flat_map(|p| std::iter::once(&mut p.volume).chain(p.children.iter_mut().map(|c| &mut c.volume))) {
        if !p.is_empty() && !seen.insert(p.clone()) {
            p.clear();
        }
    }
}

/// Was eingehängt ist und nicht mitkommt: RAID, Verschlüsselung, fremde
/// Dateisysteme.
fn left_out(m: &mut Machine, disks: &[&Block]) {
    fn visit<'a>(b: &'a Block, out: &mut Vec<&'a Block>) {
        out.push(b);
        b.children.iter().for_each(|c| visit(c, out));
    }
    let mut all = vec![];
    disks.iter().for_each(|d| visit(d, &mut all));
    let mut seen: HashSet<_> = m.disks.iter().flat_map(|d| &d.partitions).flat_map(Partition::all).map(|p| p.volume.clone()).collect();
    for b in all.iter().filter(|b| b.mountpoint.starts_with('/') && !["squashfs", "iso9660"].contains(&&*b.fstype)) {
        if seen.insert(b.mountpoint.clone()) {
            let fs = if b.fstype.is_empty() { "Dateisystem" } else { &b.fstype };
            m.not_included.push(format!("{} ({fs} auf {}, {})", b.mountpoint, b.path, human(b.size)));
            m.missing.push(b.mountpoint.clone());
        }
    }
}

/// `mounts`: Wo die Geräte in einem System liegen, das gerade nicht läuft.
pub fn layout_with(mounts: Option<&HashMap<PathBuf, String>>) -> Result<Machine> {
    let columns = "NAME,PATH,TYPE,SIZE,FSTYPE,UUID,LABEL,MOUNTPOINT,PARTTYPE,PTTYPE,MODEL,SERIAL,FSUSED,RM,TRAN";
    let firmware = if uefi() { "uefi" } else { "bios" };
    let mut m = parse_layout(&run("lsblk", &["-J", "-b", "-o", columns])?, firmware, &lvm_names(), mounts)?;
    if mounts.is_some() {
        // Das Rettungssystem kann anders gestartet sein als das installierte
        let esp = m.disks.iter().filter(|d| d.system).flat_map(|d| &d.partitions).any(|p| p.role == "esp");
        m.firmware = if esp { "uefi" } else { "bios" }.into();
    }
    Ok(m)
}

pub fn uefi() -> bool {
    Path::new("/sys/firmware/efi").exists()
}

type Names = HashMap<PathBuf, (String, String)>;

fn parse_layout(lsblk: &str, firmware: &str, lvs: &Names, mounts: Option<&HashMap<PathBuf, String>>) -> Result<Machine> {
    #[derive(Deserialize)]
    struct Out {
        blockdevices: Vec<Block>,
    }
    fn place(b: &mut Block, mounts: &HashMap<PathBuf, String>) {
        b.mountpoint = mounts.get(&real(&b.path)).cloned().unwrap_or_default();
        b.children.iter_mut().for_each(|c| place(c, mounts));
    }
    let mut out: Out = serde_json::from_str(lsblk).context("lsblk")?;
    if let Some(m) = mounts {
        out.blockdevices.iter_mut().for_each(|b| place(b, m));
    }
    let mut m = Machine { os: "linux".into(), firmware: firmware.into(), ..Machine::default() };
    let local = |d: &&Block| d.typ == "disk" && d.rm == 0 && d.tran != "usb";
    for (i, d) in out.blockdevices.iter().enumerate().filter(|(_, d)| local(d)) {
        let mut disk = Disk {
            number: i as i64,
            path: d.path.clone(),
            size: d.size,
            style: if d.pttype == "dos" { "mbr".into() } else { d.pttype.clone() },
            model: d.model.trim().into(),
            serial: d.serial.trim().into(),
            ..Disk::default()
        };
        // Dateisystem oder LVM ohne Partitionstabelle: Wiederhergestellt bekommt
        // die Platte eine, mit einer einzigen Partition
        let whole = !d.children.iter().any(|c| c.typ == "part")
            && (d.fstype == "LVM2_member" || d.mountpoint != "/" && !partition(d).volume.is_empty());
        if whole {
            disk.style = "gpt".into();
        }
        for c in d.children.iter().filter(|c| c.typ == "part").chain(whole.then_some(d)) {
            let mut p = partition(c);
            if whole {
                (p.number, p.offset, p.size) = (1, 1 << 20, d.size - (3 << 20));
            }
            if c.fstype == "zfs_member" {
                m.not_included.push(format!("ZFS auf {} ({})", c.path, human(c.size)));
            }
            for lv in c.children.iter().filter(|_| p.role == "lvm") {
                if let Some(pool) = lv.name.strip_suffix("_tdata") {
                    m.not_included.push(format!("LVM-Thin-Pool {pool} ({})", human(lv.size)));
                }
                if lv.typ != "lvm" {
                    continue;
                }
                let mut l = Partition { number: 0, offset: 0, ..partition(lv) };
                if let Some((vg, name)) = lvs.get(&real(&lv.path)) {
                    p.vg.clone_from(vg);
                    l.label.clone_from(name);
                }
                if ["lvm", "other"].contains(&&*l.role) {
                    l.role = "data".into();
                }
                p.children.push(l);
            }
            disk.partitions.push(p);
        }
        m.disks.push(disk);
    }
    once(&mut m);
    for d in &mut m.disks {
        d.system = d.partitions.iter().flat_map(Partition::all).any(|p| p.mount == "/");
    }
    left_out(&mut m, &out.blockdevices.iter().filter(local).collect::<Vec<_>>());
    Ok(m)
}

fn real(p: &str) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.into())
}

/// Gerät → Volumegruppe und Name.
fn lvm_names() -> Names {
    let out = run("lvs", &["--noheadings", "--separator", "|", "-o", "vg_name,lv_name,lv_path"]).unwrap_or_default();
    let line = |l: &str| match l.trim().split('|').collect::<Vec<_>>()[..] {
        [vg, lv, path] if !path.is_empty() => Some((real(path), (vg.into(), lv.into()))),
        _ => None,
    };
    out.lines().filter_map(line).collect()
}

/// Eingefrorener Stand eines Dateisystems. Verschwindet mit `drop`.
pub struct Snap {
    pub root: PathBuf,
    /// `lvm`, `btrfs` oder `none`
    pub kind: &'static str,
    pub warning: Option<String>,
    undo: Vec<Vec<String>>,
}

impl Drop for Snap {
    fn drop(&mut self) {
        for c in &self.undo {
            let args: Vec<&str> = c[1..].iter().map(String::as_str).collect();
            let _ = run(&c[0], &args);
        }
    }
}

fn owned(c: &[&str]) -> Vec<String> {
    c.iter().map(|s| (*s).to_owned()).collect()
}

/// Unter Linux entsteht jeder Snapshot erst, wenn sein Volume dran ist: LVM hat
/// dafür nur begrenzt Platz.
pub struct Snaps {
    pub info: &'static str,
    pub warning: Option<String>,
    pub again: bool,
}

impl Snaps {
    pub const TOGETHER: bool = false;

    #[allow(clippy::unnecessary_wraps)] // wie unter Windows
    pub fn create(_: &[String]) -> Result<Self> {
        Ok(Self { info: "", warning: None, again: false })
    }

    #[allow(clippy::unused_self)]
    pub fn of(&self, mount: &str) -> Result<Snap> {
        Snap::create(mount)
    }
}

impl Snap {
    fn create(mount: &str) -> Result<Self> {
        let out = run("findmnt", &["-n", "-o", "SOURCE,FSTYPE", "-M", mount])?;
        let mut f = out.split_whitespace();
        let (Some(src), Some(fs_type)) = (f.next(), f.next()) else { bail!("findmnt {mount}: {out:?}") };
        let src = src.split('[').next().unwrap_or(src);
        let without = |w: String| Ok(Self { root: mount.into(), kind: "none", warning: Some(w), undo: vec![] });

        if fs_type == "btrfs" {
            let dir = format!("{}/.bastion-snap", mount.trim_end_matches('/'));
            let delete = ["btrfs", "subvolume", "delete", &dir];
            if Path::new(&dir).exists() {
                let _ = run(delete[0], &delete[1..]); // Rest einer abgebrochenen Sicherung
            }
            return match run("btrfs", &["subvolume", "snapshot", "-r", mount, &dir]) {
                Ok(_) => Ok(Self { root: (&dir).into(), kind: "btrfs", warning: None, undo: vec![owned(&delete)] }),
                Err(e) => without(format!("btrfs-Snapshot fehlgeschlagen: {e:#}")),
            };
        }
        let Some((vg, lv)) = lvm_names().remove(&real(src)) else {
            return without(format!(
                "{mount} ({fs_type}) liegt weder auf LVM noch btrfs: Backup ohne Snapshot, geöffnete Dateien können inkonsistent sein"
            ));
        };
        let snap = format!("bastion_snap_{lv}");
        let dir = format!("/run/bastion/snap-{lv}");
        let name = format!("{vg}/{snap}");
        // Reste einer abgebrochenen Sicherung
        if rustix::fs::stat(&*dir).is_ok() {
            let _ = run("umount", &[&dir]);
        }
        let _ = run("lvremove", &["-f", &name]);
        if let Err(e) = run("lvcreate", &["-s", "-n", &snap, "-l", "20%ORIGIN", &format!("{vg}/{lv}")]) {
            return without(format!("LVM-Snapshot nicht möglich (freier Platz in VG {vg}?): {e:#}"));
        }
        let mut s = Self { root: (&dir).into(), kind: "lvm", warning: None, undo: vec![owned(&["lvremove", "-f", &name])] };
        fs::create_dir_all(&dir)?;
        let opts = if fs_type == "xfs" { "ro,nouuid" } else { "ro" };
        if let Err(e) = run("mount", &["-o", opts, &format!("/dev/{vg}/{snap}"), &dir]) {
            drop(s);
            return without(format!("LVM-Snapshot nicht einhängbar: {e:#}"));
        }
        s.undo.insert(0, owned(&["umount", &dir]));
        Ok(s)
    }
}

/// Einhängepunkt, in dem `p` liegt, und der Weg darunter.
pub fn volume_of(p: &str) -> (String, String) {
    let out = run("findmnt", &["-n", "-o", "TARGET", "--target", p]).unwrap_or_default();
    let vol = out.lines().next().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("/");
    (vol.into(), p.strip_prefix(vol).unwrap_or(p).trim_start_matches('/').into())
}

/// Legt ein Daten-Dateisystem neu an, mit gleicher UUID und gleichem Namen.
pub fn format_volume(mount: &str, fs_type: &str, label: &str) -> Result<()> {
    ensure!(
        !["/", "/boot", "/usr"].contains(&mount),
        "{mount} kann nicht im laufenden Betrieb formatiert werden (Image-Wiederherstellung verwenden)"
    );
    let out = run("findmnt", &["-n", "-o", "SOURCE,UUID", "-M", mount])?;
    let mut f = out.split_whitespace();
    let dev = f.next().with_context(|| format!("Quelle von {mount} unbekannt"))?;
    if let Err(e) = run("umount", &[mount]) {
        let users = run("fuser", &["-vm", mount]).unwrap_or_else(|e| e.to_string());
        bail!("{mount} ist in Benutzung: {e:#} {users}");
    }
    let made = mkfs(dev, fs_type, f.next().unwrap_or_default(), label);
    let mounted = run("mount", &[mount]);
    made?;
    mounted.map(drop)
}

pub fn mkfs(dev: &str, fs_type: &str, uuid: &str, label: &str) -> Result<()> {
    let short = uuid.replace('-', "");
    let xfs = format!("uuid={uuid}");
    let program = if fs_type == "swap" { "mkswap".into() } else { format!("mkfs.{fs_type}") };
    let (mut args, id, name): (Vec<&str>, [&str; 2], &str) = match fs_type {
        "ext2" | "ext3" | "ext4" => (vec!["-F", "-q"], ["-U", uuid], "-L"),
        "xfs" => (vec!["-f", "-q"], ["-m", &xfs], "-L"),
        "btrfs" => (vec!["-f", "-q"], ["-U", uuid], "-L"),
        "vfat" => (vec!["-F", "32"], ["-i", &short], "-n"),
        "swap" => (vec![], ["-U", uuid], "-L"),
        "ntfs" => (vec!["-Q", "-q", "-F"], ["", ""], "-L"),
        _ => bail!("Dateisystem {fs_type} wird nicht unterstützt"),
    };
    if !uuid.is_empty() {
        args.extend(id);
    }
    if !label.is_empty() {
        args.extend([name, label]);
    }
    args.push(dev);
    run(&program, &args).map(drop)
}

pub fn reboot(delay: i64, msg: &str) -> Result<()> {
    if delay <= 0 {
        return run("systemctl", &["reboot"]).map(drop);
    }
    let _ = run("wall", &[msg]);
    run("shutdown", &["-r", &format!("+{}", (delay + 59) / 60), msg]).map(drop)
}

/// Gibt es nur unter Windows.
pub fn sid() -> Option<String> {
    None
}

pub fn os_version() -> String {
    fs::read_to_string("/etc/os-release").ok().and_then(|t| pretty_name(&t)).unwrap_or_else(|| "Linux".into())
}

/// Name aus einer `os-release`.
pub fn pretty_name(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map(|v| v.trim_matches('"').to_owned())
}

/// Einstellungen des Netzes für das Rettungssystem. Ob die Adresse von
/// DHCP kam, weiß Linux nicht. Deshalb versucht es zuerst DHCP.
pub fn network() -> Vec<Value> {
    let gateways = gateways(&fs::read_to_string("/proc/net/route").unwrap_or_default());
    let dns = ["/run/systemd/resolve/resolv.conf", "/etc/resolv.conf"]
        .iter()
        .map(|p| resolvers(&fs::read_to_string(p).unwrap_or_default()))
        .find(|d| !d.is_empty())
        .unwrap_or_default();
    let one = |n: Nic| {
        let ips = n.v4();
        let gateway = gateways.get(&n.name).map(ToString::to_string).unwrap_or_default();
        (!n.mac.is_empty() && !ips.is_empty()).then(|| json!({"mac": n.mac, "dhcp": true, "ips": ips, "gateway": gateway, "dns": dns}))
    };
    nics().into_iter().filter_map(one).collect()
}

fn gateways(route: &str) -> HashMap<String, Ipv4Addr> {
    let line = |l: &str| match l.split_whitespace().take(3).collect::<Vec<_>>()[..] {
        [nic, "00000000", gw] => Some((nic.to_owned(), Ipv4Addr::from(u32::from_str_radix(gw, 16).ok()?.swap_bytes()))),
        _ => None,
    };
    route.lines().filter_map(line).collect()
}

fn resolvers(conf: &str) -> Vec<Ipv4Addr> {
    let servers = conf.lines().filter_map(|l| l.trim().strip_prefix("nameserver")?.trim().parse().ok());
    servers.filter_map(|ip| if let IpAddr::V4(v4) = ip { Some(v4) } else { None }).filter(|ip| !ip.is_loopback()).collect()
}

// ---------- Dienst ----------

pub const PROGRAM: &str = "bastion-agent";
const INSTALL_DIR: &str = "/opt/bastion";
const UNIT: &str = "/etc/systemd/system/bastion-agent.service";

pub fn install_dir() -> PathBuf {
    INSTALL_DIR.into()
}

pub fn state_dir() -> PathBuf {
    home().unwrap_or_else(|| "/var/lib/bastion".into())
}

pub fn config_path() -> PathBuf {
    home().unwrap_or_else(|| "/etc/bastion".into()).join("agent.json")
}

pub fn install_service(program: &Path) -> Result<()> {
    let unit = format!(
        "[Unit]
Description=Bastion Backup Agent
After=network-online.target
Wants=network-online.target

[Service]
ExecStart={} run
Restart=always
RestartSec=5
Nice=10
IOSchedulingClass=idle

[Install]
WantedBy=multi-user.target
",
        program.display()
    );
    fs::write(UNIT, unit).context(UNIT)?;
    run("systemctl", &["daemon-reload"])?;
    run("systemctl", &["enable", PROGRAM])?;
    run("systemctl", &["restart", PROGRAM]).map(drop)
}

/// Führt den Agent aus. Als Dienst beendet ihn systemd, `stop` ist hier unnötig.
pub fn run_service(serve: fn() -> Result<()>, _stop: fn()) -> Result<()> {
    serve()
}

pub fn stop_service() {
    let _ = run("systemctl", &["stop", PROGRAM]);
}

pub fn uninstall() {
    let _ = run("systemctl", &["disable", PROGRAM]);
    let _ = fs::remove_file(UNIT);
    for d in ["/etc/bastion".into(), state_dir(), INSTALL_DIR.into()] {
        let _ = fs::remove_dir_all(d);
    }
    stop_service(); // aus dem Dienst heraus endet der Agent hier
    let _ = run("systemctl", &["daemon-reload"]);
}

// ---------- Image im laufenden System zurückspielen ----------

const STAGE: &str = "/boot/bastion";
const GRUB_ENTRY: &str = "/etc/grub.d/42_bastion";
const ENTRY: &str = "Bastion Restore";

fn update_grub() -> Result<()> {
    first_ok(&[&["update-grub"], &["grub2-mkconfig", "-o", "/boot/grub2/grub.cfg"], &["grub-mkconfig", "-o", "/boot/grub/grub.cfg"]])
        .map(drop)
}

pub fn unstage() {
    if fs::remove_file(GRUB_ENTRY).is_ok() {
        let _ = update_grub();
    }
    let _ = fs::remove_dir_all(STAGE);
}

/// Auftrag, für den das Rettungssystem bereitlag.
pub fn staged_job() -> Option<i64> {
    let job = fs::read_to_string(format!("{STAGE}/job")).ok();
    if job.is_some() || Path::new(GRUB_ENTRY).exists() {
        unstage();
    }
    job?.trim().parse().ok()
}

/// Dateien des Rettungssystems auf dem Server und ihre Namen in `/boot`.
const RESCUE: [(&str, &str); 2] = [("rescue/linux-vmlinuz", "vmlinuz"), ("rescue/linux-initrd.img", "initrd.img")];

/// Legt das Rettungssystem nach `/boot` und startet es beim nächsten Mal.
pub fn stage(job: i64, ticket: &Value, fetch: &dyn Fn(&str, &Path) -> Result<()>) -> Result<()> {
    unstage();
    let r = (|| {
        fs::create_dir_all(STAGE)?;
        fs::set_permissions(STAGE, PermissionsExt::from_mode(0o700))?;
        for (from, to) in RESCUE {
            fetch(from, &Path::new(STAGE).join(to)).context("Rettungssystem nicht verfügbar")?;
        }
        super::write_private(&Path::new(STAGE).join("ticket.json"), &serde_json::to_vec(ticket)?)?;
        let rel = first_ok(&[&["grub-mkrelpath", STAGE], &["grub2-mkrelpath", STAGE]]).context("GRUB nicht gefunden")?;
        let script = format!(
            "#!/bin/sh
cat <<'EOF'
menuentry '{ENTRY}' --id bastion-restore {{
	insmod part_gpt
	insmod part_msdos
	insmod ext2
	insmod xfs
	insmod btrfs
	search --no-floppy --file --set=root {rel}/vmlinuz
	linux {rel}/vmlinuz bastion.auto=1 quiet
	initrd {rel}/initrd.img
}}
EOF
"
        );
        fs::write(GRUB_ENTRY, script)?;
        fs::set_permissions(GRUB_ENTRY, PermissionsExt::from_mode(0o755))?;
        update_grub()?;
        first_ok(&[&["grub-reboot", ENTRY], &["grub2-reboot", ENTRY]])?;
        super::write_private(&Path::new(STAGE).join("job"), job.to_string().as_bytes())
    })();
    if r.is_err() {
        unstage();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks() {
        let lsblk = r#"{"blockdevices":[
          {"name":"sr0","path":"/dev/sr0","type":"rom","size":1,"rm":true},
          {"name":"sdz","path":"/dev/sdz","type":"disk","size":"34359738368","pttype":"gpt","model":"QEMU ","serial":null,"rm":"0","tran":"sata","children":[
            {"name":"sdz1","path":"/dev/sdz1","type":"part","size":1048576,"parttype":"21686148-6449-6E6F-744E-656564454649","mountpoint":null},
            {"name":"sdz2","path":"/dev/sdz2","type":"part","size":536870912,"fstype":"vfat","parttype":"c12a7328-f81f-11d2-ba4b-00a0c93ec93b","mountpoint":"/boot/efi","fsused":"100"},
            {"name":"sdz3","path":"/dev/sdz3","type":"part","size":100,"fstype":"LVM2_member","children":[
              {"name":"vg-root","path":"/dev/mapper/vg-root","type":"lvm","size":50,"fstype":"ext4","mountpoint":"/","fsused":7},
              {"name":"vg-swap","path":"/dev/mapper/vg-swap","type":"lvm","size":5,"fstype":"swap","mountpoint":"[SWAP]"},
              {"name":"vg-pool_tdata","path":"/dev/mapper/vg-pool_tdata","type":"lvm","size":40}]},
            {"name":"sdz4","path":"/dev/sdz4","type":"part","size":1073741824,"fstype":"zfs_member"}]}]}"#;
        let names = Names::from([("/dev/mapper/vg-root".into(), ("vg".into(), "root".into()))]);
        let m = parse_layout(lsblk, "uefi", &names, None).unwrap();
        let [d] = &m.disks[..] else { panic!("{} Platten", m.disks.len()) };
        assert_eq!((d.number, d.size, d.system, &*d.model), (1, 32 << 30, true, "QEMU"));
        let roles: Vec<_> = d.partitions.iter().map(|p| &*p.role).collect();
        assert_eq!(roles, ["biosboot", "esp", "lvm", "other"]);
        let lvm = &d.partitions[2];
        assert_eq!((&*lvm.vg, &*lvm.children[0].label, &*lvm.children[0].role, lvm.children[0].used), ("vg", "root", "system", 7));
        assert_eq!((&*lvm.children[1].role, &*lvm.children[1].volume), ("swap", ""));
        assert_eq!(m.not_included, ["LVM-Thin-Pool vg-pool (40 B)", "ZFS auf /dev/sdz4 (1,1 GB)"]);
        let keys: Vec<_> = super::super::sources(&m).into_iter().map(|s| s.key).collect();
        assert_eq!(keys, ["/boot/efi", "/"]);
    }

    #[test]
    fn disks_without_table() {
        let lsblk = r#"{"blockdevices":[
          {"name":"sdx","path":"/dev/sdx","type":"disk","size":9663676416,"fstype":"LVM2_member","children":[
            {"name":"vg-srv","path":"/dev/mapper/vg-srv","type":"lvm","size":6000000000,"fstype":"xfs","mountpoint":"/srv"},
            {"name":"vg-root","path":"/dev/mapper/vg-root","type":"lvm","size":9000000000,"fstype":"ext4","mountpoint":"/"}]},
          {"name":"sdy","path":"/dev/sdy","type":"disk","size":10737418240,"pttype":"gpt","children":[
            {"name":"sdy1","path":"/dev/sdy1","type":"part","size":536870912,"fstype":"vfat","mountpoint":"/boot/efi"},
            {"name":"sdy2","path":"/dev/sdy2","type":"part","size":9000000000,"fstype":"LVM2_member","children":[
              {"name":"vg-root","path":"/dev/mapper/vg-root","type":"lvm","size":9000000000,"fstype":"ext4","mountpoint":"/"}]}]},
          {"name":"sdz","path":"/dev/sdz","type":"disk","size":3221225472,"fstype":"ext4","uuid":"u","mountpoint":"/daten"},
          {"name":"sdv","path":"/dev/sdv","type":"disk","size":3221225472,"fstype":"ext4"},
          {"name":"sdw","path":"/dev/sdw","type":"disk","size":3000000000,"pttype":"gpt","children":[
            {"name":"sdw1","path":"/dev/sdw1","type":"part","size":3000000000,"fstype":"linux_raid_member","children":[
              {"name":"md0","path":"/dev/md0","type":"raid1","size":3000000000,"fstype":"ext4","mountpoint":"/raid"}]}]},
          {"name":"sdu","path":"/dev/sdu","type":"disk","size":3000000000,"fstype":"ext4","mountpoint":"/usb","tran":"usb"}]}"#;
        let names = ["srv", "root"].map(|n| (PathBuf::from(format!("/dev/mapper/vg-{n}")), ("vg".to_owned(), n.to_owned())));
        let m = parse_layout(lsblk, "uefi", &names.into(), None).unwrap();
        let of =
            |d: &Disk| d.partitions.iter().flat_map(Partition::all).map(|p| p.volume.clone()).filter(|v| !v.is_empty()).collect::<Vec<_>>();
        let got: Vec<_> = m.disks.iter().map(|d| (&*d.path, d.system, of(d))).collect();
        // Das LVM aus zwei Platten steht einmal da, bei der Startpartition
        let all = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            got,
            [
                ("/dev/sdx", false, vec![]),
                ("/dev/sdy", true, all(&["/boot/efi", "/", "/srv"])),
                ("/dev/sdz", false, all(&["/daten"])),
                ("/dev/sdv", false, vec![]),
                ("/dev/sdw", false, vec![])
            ]
        );
        let whole = &m.disks[2];
        assert_eq!((&*whole.style, whole.partitions[0].number, &*whole.partitions[0].uuid), ("gpt", 1, "u"));
        assert_eq!((m.missing, m.not_included), (all(&["/raid"]), all(&["/raid (ext4 auf /dev/md0, 3 GB)"])));
    }

    #[test]
    fn net() {
        let g = gateways("Iface\tDestination\tGateway\neth0\t00000000\t010200C0\t0003\neth0\t000200C0\t00000000\t0001\n");
        assert_eq!(g, HashMap::from([("eth0".into(), Ipv4Addr::new(192, 0, 2, 1))]));
        let dns = resolvers("# nameserver 1.1.1.1\nnameserver 127.0.0.53\nnameserver 2001:db8::1\nnameserver 192.0.2.53\n");
        assert_eq!(dns, [Ipv4Addr::new(192, 0, 2, 53)]);
    }

    #[test]
    fn btrfs_subvolumes() {
        let part = Partition { uuid: "u1".into(), mount: "/home".into(), role: "data".into(), ..Partition::default() };
        let mut m = Machine { disks: vec![Disk { partitions: vec![part], ..Disk::default() }], ..Machine::default() };
        subvolumes(&mut m, "u1 /@ /\nu1 /@home /home\nu1 /@/.snapshots /.snapshots\nu1 /@home /srv/home\nu2 / /mnt\n");
        assert_eq!(
            (m.disks[0].system, &*m.disks[0].partitions[0].role, m.not_included),
            (true, "system", vec!["/home (eigenes btrfs-Subvolume)".into()])
        );
    }
}
