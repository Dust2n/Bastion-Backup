//! Rettungssystem unter WinPE: Platten einrichten, Netz, Neustart.

use super::Disk;
use super::ui::Server;
use crate::foreign::{PsDisk, PsPart};
use crate::report::Report;
use crate::restore::{self, Sink};
use crate::say;
use crate::system::{hostname, run};
use anyhow::{Context, Result, ensure};
use bastion_core::layout::{self, Machine, Planned};
use bastion_core::model::{Snapshot, Volume};
use bastion_core::{guid, store};
use bastion_windows::disk::{
    self, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY,
};
use bastion_windows::file::{self, EXISTING, READ, SHARE_KEEP, WRITE, WRITE_THROUGH};
use bastion_windows::{console, registry, system as win};
use crossbeam_channel::{Receiver, unbounded};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::thread;

// ---------- Konsole ----------

pub struct Console {
    pub keys: Receiver<u8>,
    old: Mutex<Option<console::Console>>,
}

/// Tasten als dieselben Zeichen wie unter Linux.
fn bytes(k: &console::Key) -> Vec<u8> {
    let s: &[u8] = match k.code {
        0x08 => b"\x7f",
        0x09 => b"\t",
        0x0d => b"\r",
        0x1b => b"\x1b",
        0x21 => b"\x1b[5~",
        0x22 => b"\x1b[6~",
        0x23 => b"\x1b[F",
        0x24 => b"\x1b[H",
        0x26 => b"\x1b[A",
        0x28 => b"\x1b[B",
        _ => return k.char.map(|c| c.to_string().into_bytes()).unwrap_or_default(),
    };
    s.into()
}

impl Console {
    pub fn open() -> Option<Self> {
        let old = console::Console::full().ok()?;
        let (tx, keys) = unbounded();
        thread::spawn(move || {
            while let Ok(k) = console::key() {
                if bytes(&k).into_iter().try_for_each(|b| tx.send(b)).is_err() {
                    break;
                }
            }
        });
        Some(Self { keys, old: Mutex::new(Some(old)) })
    }

    pub fn close(&self) {
        crate::upload::lock(&self.old).take();
    }
}

/// Spalten und Zeilen.
pub fn screen_size() -> (usize, usize) {
    console::size().filter(|(w, h)| *w >= 40 && *h >= 15).unwrap_or((80, 25))
}

/// Zeigt keine Eingaben, solange der Rückgabewert lebt.
pub fn hide_input() -> Option<console::Console> {
    console::Console::hidden().ok()
}

pub fn set_keyboard(english: bool) -> bool {
    let (id, both) = if english { ("00000409", "0409:00000409") } else { ("00000407", "0407:00000407") };
    let _ = run("wpeutil.exe", &["SetKeyboardLayout", both]);
    console::set_keyboard(id); // gilt sofort, wpeutil erst für neue Fenster
    console::keyboard() == if english { 0x0409 } else { 0x0407 }
}

pub fn caps_lock() -> bool {
    console::caps_lock()
}

// ---------- Rechner ----------

pub fn configured() -> Server {
    let own = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("rescue.json")));
    let all = [own, Some("X:\\bastion\\rescue.json".into())];
    let read = |p: PathBuf| {
        let b = fs::read(p).ok()?;
        // Manche Editoren stellen der Datei ein Zeichen voran
        serde_json::from_slice::<Server>(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).ok()
    };
    let s = all.into_iter().flatten().find_map(read).unwrap_or_default();
    Server::new(&s.url, &s.fingerprint)
}

pub const PLATFORM: &str = "windows-amd64";
pub const PROGRAM: &str = "bastion-agent.exe";

pub fn executable(_: &Path) -> Result<()> {
    Ok(())
}

/// Macht mit `c` anstelle dieses Programms weiter.
pub fn replace(c: &mut Command) -> Result<()> {
    let code = c.status()?.code();
    std::process::exit(code.unwrap_or(1))
}

/// Kennungen aller Geräte am PCI- und USB-Bus wie `VEN_8086&DEV_15F3`, dazu
/// ob es eine Netzwerkkarte ist. Bei USB weiß das ohne Treiber niemand.
fn devices() -> Vec<(String, bool)> {
    let mut out = vec![];
    for bus in ["PCI", "USB"] {
        let Ok(all) = registry::machine(&format!(r"SYSTEM\CurrentControlSet\Enum\{bus}")) else { continue };
        for name in all.keys() {
            let id = name.split('&').take(2).collect::<Vec<_>>().join("&").to_uppercase();
            let one = all.open(&name).ok();
            let card = one.is_some_and(|d| {
                d.keys().iter().filter_map(|n| d.open(n).ok()?.bytes("CompatibleIDs")).any(|c| utf16(&c).contains("CC_02"))
            });
            out.push((id, card));
        }
    }
    out
}

/// Sagt, welcher Treiber fehlt.
pub fn missing_card() -> String {
    let ids: Vec<_> = devices().into_iter().filter(|d| d.1).map(|d| d.0).collect();
    if ids.is_empty() { String::new() } else { format!(". Kennung: {}", ids.join(", ")) }
}

/// Ohne Netzwerkkarte helfen oft die Treiber des Windows auf der Platte.
pub fn network_drivers(rep: &Report) {
    if !in_rescue() {
        return;
    }
    let ids: Vec<_> = devices().into_iter().map(|d| d.0).collect();
    for l in win::letters().into_iter().filter(|l| *l != 'X') {
        let store = format!(r"{l}:\Windows\System32\DriverStore\FileRepository");
        for dir in fs::read_dir(store).into_iter().flatten().flatten() {
            for f in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                let p = f.path();
                if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("inf")) || !fs::read(&p).is_ok_and(|b| for_card(&b, &ids)) {
                    continue;
                }
                say!(rep, "Netzwerktreiber aus dem Windows auf {l}: {}", p.display());
                if let Err(e) = run("drvload.exe", &[&p.to_string_lossy()]) {
                    say!(rep, "Treiber nicht geladen: {e:#}");
                }
            }
        }
        for _ in 0..10 {
            if !super::cards().is_empty() {
                return;
            }
            thread::sleep(std::time::Duration::from_secs(1));
        }
    }
}

fn utf16(b: &[u8]) -> String {
    String::from_utf16_lossy(&b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())
}

/// Ist das ein Netzwerktreiber für eines dieser Geräte?
fn for_card(inf: &[u8], ids: &[String]) -> bool {
    let text = match inf {
        [0xff, 0xfe, rest @ ..] => utf16(rest),
        _ => String::from_utf8_lossy(inf).into_owned(),
    };
    let text = text.to_uppercase();
    let class = text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "CLASS");
    class.is_some_and(|(_, v)| v.split(';').next().is_some_and(|v| v.trim() == "NET")) && ids.iter().any(|id| text.contains(&**id))
}

/// Netz und Treiber richtet `wpeinit` vor dem Start ein. Buchstaben bekommen
/// aber nicht immer alle Laufwerke, zum Beispiel beim Start über Ventoy.
/// Startpartition und Wiederherstellung bleiben ohne.
pub fn prepare() {
    if !in_rescue() {
        return;
    }
    for v in win::hidden_volumes() {
        let Ok((d, p)) = place(v.trim_end_matches('\\')) else { continue };
        if !table(d).is_ok_and(|t| t.iter().any(|e| e.number == p && e.holds_data())) {
            continue;
        }
        let used = win::letters();
        let Some(l) = ('C'..='Z').find(|l| *l != 'X' && !used.contains(l)) else { return };
        let _ = win::set_letter(l, &v);
    }
}

pub fn reboot() {
    let _ = run("wpeutil.exe", &["reboot"]);
}

pub fn power_off() {
    let _ = run("wpeutil.exe", &["shutdown"]);
}

// ---------- Netz ----------

fn netsh(args: &[&str]) -> Result<()> {
    run("netsh.exe", &[&["interface", "ipv4"], args].concat()).map(drop)
}

pub fn set_dhcp(card: &str) -> Result<()> {
    let name = format!("name={card}");
    // Ist DHCP schon an, meldet netsh einen Fehler
    let _ = netsh(&["set", "address", &name, "source=dhcp"]);
    let _ = netsh(&["set", "dnsservers", &name, "source=dhcp"]);
    let _ = run("ipconfig.exe", &["/renew", card]);
    Ok(())
}

pub fn set_address(card: &str, ip: Ipv4Addr, bits: u32, gateway: Option<Ipv4Addr>, dns: &[Ipv4Addr]) -> Result<()> {
    let name = format!("name={card}");
    let mask = Ipv4Addr::from(u32::MAX.checked_shl(32 - bits).unwrap_or(0));
    let mut args =
        vec!["set".into(), "address".into(), name.clone(), "source=static".into(), format!("address={ip}"), format!("mask={mask}")];
    if let Some(g) = gateway {
        args.extend([format!("gateway={g}"), "gwmetric=1".into()]);
    }
    netsh(&args.iter().map(|a| &**a).collect::<Vec<_>>())?;
    let first = dns.first().map_or("none".into(), ToString::to_string);
    let _ = netsh(&["set", "dnsservers", &name, "source=static", &format!("address={first}"), "register=none", "validate=no"]);
    for (i, d) in dns.iter().enumerate().skip(1) {
        let _ = netsh(&["add", "dnsservers", &name, &format!("address={d}"), &format!("index={}", i + 1), "validate=no"]);
    }
    Ok(())
}

// ---------- Platten ----------

fn physical(n: usize) -> String {
    format!("\\\\.\\PhysicalDrive{n}")
}

fn number<const N: usize>(b: &[u8], at: usize) -> Option<[u8; N]> {
    b.get(at..at + N)?.try_into().ok()
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    number(b, at).map_or(0, u32::from_le_bytes)
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    number(b, at).map_or(0, u64::from_le_bytes)
}

/// Fragt die Geräte selbst: Ein schlankes WinPE hat kein PowerShell.
/// Dazu, ob sie über USB angeschlossen ist.
pub fn detail(n: usize) -> Option<(Disk, bool)> {
    const USB: u32 = 7;
    let f = disk::device(&physical(n)).ok()?;
    let geometry = disk::ask(&f, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256).ok()?;
    let mut d = Disk { number: n, name: physical(n), path: physical(n), size: u64_at(&geometry, 24) as i64, ..Disk::default() };
    let mut usb = false;
    if let Ok(b) = disk::ask(&f, IOCTL_STORAGE_QUERY_PROPERTY, &[0; 12], 1024) {
        let text = |at| {
            let from = u32_at(&b, at) as usize;
            let t = b.get(from..).filter(|_| from > 0).unwrap_or_default();
            String::from_utf8_lossy(t.split(|b| *b == 0).next().unwrap_or_default()).trim().to_owned()
        };
        d.model = format!("{} {}", text(12), text(16)).trim().into();
        d.serial = text(24);
        usb = u32_at(&b, 28) == USB;
    }
    (d.size > 0).then_some((d, usb))
}

pub fn disks_all() -> Vec<(Disk, bool)> {
    (0..64).filter_map(detail).collect()
}

/// Platten, auf die eine Wiederherstellung schreiben darf.
pub fn disks() -> Result<Vec<Disk>> {
    // USB: das Rettungsmedium selbst oder eine externe Platte
    let all: Vec<_> = disks_all().into_iter().filter(|(_, usb)| !usb).map(|(d, _)| d).collect();
    ensure!(!all.is_empty(), "keine Festplatte gefunden (fehlender Speicher-Treiber? Bei VMs SATA/AHCI statt virtio wählen)");
    Ok(all)
}

#[derive(Debug, PartialEq)]
struct Entry {
    number: u32,
    offset: u64,
    /// Art der Partition, bei GPT 16 Byte.
    kind: Vec<u8>,
    /// Woran Windows sie wiedererkennt (`MountedDevices`).
    id: Vec<u8>,
}

impl Entry {
    /// Gewöhnliches Laufwerk: weder versteckt noch für Start oder Wartung.
    fn holds_data(&self) -> bool {
        const BASIC: [u8; 16] = [0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99, 0xc7];
        self.kind == BASIC || matches!(self.kind[..], [0x01 | 0x04 | 0x06 | 0x07 | 0x0b | 0x0c | 0x0e])
    }
}

const MSR: [u8; 16] = [0x16, 0xe3, 0xc9, 0xe3, 0x5c, 0x0b, 0xb8, 0x4d, 0x81, 0x7d, 0xf9, 0x2d, 0xf0, 0x02, 0x15, 0xae];

fn entries(b: &[u8]) -> Vec<Entry> {
    let gpt = u32_at(b, 0) == 1;
    let one = |e: &[u8; 144]| {
        let (offset, len) = (u64_at(e, 8), u64_at(e, 16));
        let (kind, id) = if gpt {
            (e[32..48].to_vec(), [b"DMIO:ID:", &e[48..64]].concat())
        } else {
            (vec![e[32]], [&b[8..12], &offset.to_le_bytes()].concat())
        };
        (len > 0).then(|| Entry { number: u32_at(e, 24), offset, kind, id })
    };
    b.get(48..).unwrap_or_default().as_chunks::<144>().0.iter().take(u32_at(b, 4) as usize).filter_map(one).collect()
}

/// Aufteilung einer Platte, noch ohne Laufwerke und Dateisysteme.
fn described(b: &[u8]) -> PsDisk {
    let gpt = u32_at(b, 0) == 1;
    let part = |e: Entry, raw: &[u8]| PsPart {
        number: e.number.into(),
        offset: e.offset as i64,
        size: u64_at(raw, 16) as i64,
        gpt_type: if gpt { guid(&e.kind, true) } else { String::new() },
        mbr_type: if gpt { 0 } else { e.kind[0].into() },
        active: !gpt && raw[33] != 0,
        guid: if gpt { guid(&e.id[8..], true) } else { String::new() },
        ..PsPart::default()
    };
    let raw = |e: &Entry| b[48..].as_chunks::<144>().0.iter().find(|r| u32_at(*r, 24) == e.number && u64_at(*r, 8) == e.offset);
    // Nummer 0 hat bei MBR der Rahmen um die logischen Laufwerke
    let all = entries(b).into_iter().filter(|e| e.number > 0);
    PsDisk {
        style: if gpt { "GPT" } else { "MBR" }.into(),
        signature: if gpt { 0 } else { u32_at(b, 8) },
        partitions: all.filter_map(|e| raw(&e).map(|r| r.to_vec()).map(|r| part(e, &r))).collect(),
        ..PsDisk::default()
    }
}

pub fn layout_of(disk: usize) -> Result<PsDisk> {
    let f = disk::device(&physical(disk))?;
    Ok(described(&disk::ask(&f, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], 48 + 128 * 144)?))
}

fn table(disk: usize) -> Result<Vec<Entry>> {
    let f = disk::device(&physical(disk))?;
    Ok(entries(&disk::ask(&f, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], 48 + 128 * 144)?))
}

/// Platte und Partition hinter einem Laufwerksbuchstaben.
pub fn location(letter: char) -> Result<(usize, u32)> {
    place(&format!("\\\\.\\{letter}:"))
}

fn place(device: &str) -> Result<(usize, u32)> {
    let b = disk::ask(&disk::device(device)?, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], 12)?;
    ensure!(b.len() >= 12, "Gerätenummer nicht lesbar");
    Ok((u32_at(&b, 4) as usize, u32_at(&b, 8)))
}

/// Laufwerke außer dem Rettungssystem selbst.
fn others() -> impl Iterator<Item = char> {
    win::letters().into_iter().filter(|l| ('C'..='Z').contains(l) && *l != 'X')
}

/// Platten und Sticks mit Laufwerksbuchstaben, ohne das Rettungssystem.
pub fn drives() -> impl Iterator<Item = char> {
    win::drives().into_iter().filter(|l| ('C'..='Z').contains(l) && *l != 'X')
}

/// Sucht auf allen Laufwerken nach einem Auftrag. Der im neuen Gast heißt
/// anders als der, den ein laufendes System für den Neustart ablegt.
pub fn find_ticket() -> Option<super::Ticket> {
    others().find_map(|l| {
        ["bastion-vm.json", "BastionRecovery\\ticket.json"].iter().find_map(|p| {
            let t: super::Ticket = serde_json::from_slice(&fs::read(format!("{l}:\\{p}")).ok()?).ok()?;
            (t.image_vm == (*p == "bastion-vm.json")).then_some(t)
        })
    })
}

pub fn find_exports() -> Vec<super::Export> {
    let on = |l: char| {
        let disks: Vec<_> = location(l).map(|(n, _)| physical(n)).into_iter().collect();
        let files = super::exports_in(Path::new(&format!("{l}:\\")));
        files.into_iter().map(move |(path, size)| super::Export { path, size, disks: disks.clone() })
    };
    others().flat_map(on).collect()
}

// ---------- Partitionieren ----------

/// Leert eine Platte und macht daraus ein Laufwerk für Sicherungen.
pub fn format_target(d: &Disk) -> Result<char> {
    let used = win::letters();
    let l = ('D'..='W').rev().find(|l| !used.contains(l)).context("keine freien Laufwerksbuchstaben in WinPE")?;
    // Manche Sticks kennen nur MBR
    let s = "clean\nconvert gpt noerr\ncreate partition primary\nformat fs=ntfs quick label=\"Backup\"";
    diskpart(&format!("{}{s}\nassign letter={l}\nexit\n", select(d.number)))?;
    Ok(l)
}

/// Eine Platte mit ihrer neuen Aufteilung.
pub struct Job<'a> {
    pub disk: &'a Disk,
    pub source: &'a layout::Disk,
    pub plan: Vec<Planned<'a>>,
}

/// Laufwerke des neuen Systems.
pub struct Mounts {
    /// Volume in der Sicherung → Ordner
    pub dirs: HashMap<String, PathBuf>,
    /// Alle vergebenen Buchstaben, auch der Startpartition.
    letters: Vec<char>,
    /// Laufwerk mit Windows und das, von dem es startet.
    system: Option<char>,
    boot: Option<char>,
}

fn diskpart(script: &str) -> Result<()> {
    let p = std::env::temp_dir().join(format!("bastion-{}.txt", std::process::id()));
    fs::write(&p, script)?;
    let r = run("diskpart.exe", &["/s", &p.to_string_lossy()]).map(drop);
    let _ = fs::remove_file(p);
    r.context("diskpart")
}

fn select(n: usize) -> String {
    format!("select disk {n}\nonline disk noerr\nattributes disk clear readonly noerr\n")
}

/// diskpart lehnt `label=""` ab.
fn label_arg(label: &str) -> String {
    let l = label.replace(['"', '\r', '\n'], "");
    if l.is_empty() { l } else { format!(" label=\"{l}\"") }
}

pub use crate::system::write_private;

/// Kann dieses Rettungssystem das zurückspielen? Vor dem Löschen gefragt.
pub fn supports(os: &str) -> Result<()> {
    ensure!(os == "windows", "das ist ein Linux-System. Dafür das Linux-Rettungssystem starten");
    Ok(())
}

/// Teilt die Platten auf. Die erste trägt das System.
pub fn partition(jobs: &[Job], _: &str) -> Result<Mounts> {
    let mut m = Mounts { dirs: HashMap::new(), letters: vec![], system: None, boot: None };
    for (i, j) in jobs.iter().enumerate() {
        m.format(j, i == 0).with_context(|| format!("Datenträger {}", j.disk.number))?;
    }
    Ok(m)
}

impl Mounts {
    pub fn sink(&self, dir: &Path, os: &str, v: &Volume, _: &Report) -> Result<Box<dyn Sink>> {
        restore::whole(dir, os, &v.fs)
    }

    fn letter(&mut self, wish: char) -> Result<char> {
        let used = win::letters();
        let free = |l: &char| !used.contains(l) && !self.letters.contains(l) && *l != 'X';
        let l = std::iter::once(wish).chain(('D'..='Z').rev()).find(free).context("keine freien Laufwerksbuchstaben in WinPE")?;
        self.letters.push(l);
        Ok(l)
    }

    fn format(&mut self, j: &Job, first: bool) -> Result<()> {
        let (gpt, n) = (j.source.style == "gpt", j.disk.number);
        ensure!(gpt || j.plan.len() <= 4, "MBR erlaubt höchstens 4 primäre Partitionen, Plan hat {}", j.plan.len());
        diskpart(&format!("{}clean\nconvert {}\nexit\n", select(n), if gpt { "gpt" } else { "mbr" }))?;
        // Manche Versionen legen mit der Tabelle gleich eine MSR an
        let has_msr = gpt && table(n).is_ok_and(|t| t.iter().any(|e| e.kind == MSR));
        let has_boot = j.plan.iter().any(|p| p.source.role == "boot");
        let mut s = select(n);
        for (i, p) in j.plan.iter().enumerate() {
            let (role, src) = (&*p.source.role, p.source);
            // Die letzte bekommt den Rest, das gleicht Rundungen aus
            let size = if i + 1 == j.plan.len() { String::new() } else { format!(" size={}", p.size >> 20) };
            match role {
                "msr" => {
                    if !has_msr {
                        s += &format!("create partition msr size={}\n", p.size >> 20);
                    }
                    continue;
                }
                "esp" => {
                    let l = self.letter('S')?;
                    s += &format!("create partition efi{size}\nformat quick fs=fat32 label=\"System\"\nassign letter={l}\n");
                    if first {
                        self.boot = self.boot.or(Some(l));
                    }
                }
                _ => {
                    let l = self.letter(match role {
                        "boot" => 'S',
                        "system" => 'W',
                        _ => 'R',
                    })?;
                    let fs = if src.fs.is_empty() { "ntfs" } else { &src.fs };
                    ensure!(fs.bytes().all(|b| b.is_ascii_alphanumeric()), "Dateisystem {fs:?} unbekannt");
                    let label = if role == "boot" && src.label.is_empty() { "System-reserviert" } else { &src.label };
                    s += &format!("create partition primary{size}\nformat quick fs={fs}{}\n", label_arg(label));
                    if !gpt && (role == "boot" || role == "system" && !has_boot) {
                        s += "active\n";
                    }
                    if gpt && role == "recovery" {
                        s += "set id=\"de94bba4-06d1-4d40-a16a-bfd50179d6ac\"\ngpt attributes=0x8000000000000001\n";
                    }
                    s += &format!("assign letter={l}\n");
                    if role == "boot" && first {
                        self.boot = Some(l);
                    }
                    if role == "system" && first {
                        self.system = Some(l);
                    }
                    if !src.volume.is_empty() {
                        self.dirs.insert(src.volume.clone(), format!("{l}:\\").into());
                    }
                }
            }
        }
        diskpart(&(s + "exit\n"))
    }

    /// Bis dahin gibt es die letzten Dateien nur im Arbeitsspeicher.
    pub fn flush(&self) -> Result<()> {
        self.letters.iter().try_for_each(|l| disk::flush(*l).with_context(|| format!("{l}: nicht vollständig geschrieben")))
    }

    /// Ordner mit der Konfiguration des Agents im neuen System.
    pub fn agent_dir(&self, _: &layout::Disk) -> Option<PathBuf> {
        Some(format!("{}:\\ProgramData\\Bastion", self.system?).into())
    }

    fn config(&self) -> Result<PathBuf> {
        Ok(format!("{}:\\Windows\\System32\\config\\SYSTEM", self.system.context("keine Systempartition im Plan")?).into())
    }
}

// ---------- Startfähig machen ----------

pub fn make_bootable(job: &Job, m: &mut Mounts, rep: &Report, _: &Snapshot, _: &Machine) -> Result<()> {
    let system = m.system.context("keine Systempartition im Plan")?;
    let firmware = if job.source.style == "gpt" { "UEFI" } else { "BIOS" };
    let boot = m.boot.unwrap_or(system);
    // Von einem laufenden Windows aus änderte bcdboot dessen Startmenü
    ensure!(in_rescue(), "{} ist kein Rettungssystem", hostname());
    run("bcdboot.exe", &[&format!("{system}:\\Windows"), "/s", &format!("{boot}:"), "/f", firmware])?;
    // Zeigt auf die alte Wiederherstellungspartition, die es hier nicht gibt.
    // Damit ließe sich BitLocker nicht einschalten. Windows legt sie neu an
    match std::fs::remove_file(format!("{system}:\\Windows\\System32\\Recovery\\ReAgent.xml")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            say!(rep, "Warnung: ReAgent.xml nicht entfernt ({e}). BitLocker lässt sich damit nicht einschalten")
        }
        _ => {}
    }
    let _ = super::forget_failed_boots(format!("{system}:\\Windows\\{}", super::BOOT_LOG).as_ref());
    if let Err(e) = keep_letters(m) {
        // Meist nennt Windows sein eigenes Laufwerk auch so wieder C:
        say!(
            rep,
            "Warnung: Laufwerksbuchstaben konnten nicht übernommen werden ({e:#}). Falls Windows nach dem Start nicht C: ist, MountedDevices prüfen."
        );
    }
    Ok(())
}

pub fn in_rescue() -> bool {
    registry::machine("SYSTEM\\CurrentControlSet\\Control\\MiniNT").is_ok()
}

/// Verweist die Buchstaben in der Registrierung des neuen Systems auf die
/// neuen Partitionen: `C:` bleibt `C:`.
fn keep_letters(m: &Mounts) -> Result<()> {
    let mut values = vec![];
    for (volume, dir) in &m.dirs {
        let here = dir.to_string_lossy().chars().next().context("Laufwerk")?;
        let (disk, part) = location(here)?;
        let e = table(disk)?.into_iter().find(|e| e.number == part).with_context(|| format!("{here}: Partition nicht gefunden"))?;
        if volume.len() == 2 && volume.ends_with(':') {
            values.push((format!("\\DosDevices\\{}", volume.to_uppercase()), e.id));
        }
    }
    ensure!(!values.is_empty(), "keine Laufwerke");
    // Erst mit dem Aushängen steht alles auf der Platte, und das geht nur,
    // wenn darin kein Schlüssel mehr offen ist: `k` muss vor `hive` wegfallen
    let hive = registry::load(&m.config()?)?;
    let k = hive.create("MountedDevices")?;
    for n in k.names().iter().filter(|n| n.starts_with("\\DosDevices\\")) {
        k.delete(n)?;
    }
    Ok(values.iter().try_for_each(|(n, v)| k.set_bytes(n, v))?)
}

/// Treiber für die virtuelle Hardware der neuen VM: Sie müssen schon beim
/// Start von Windows laufen.
pub fn prepare_guest(kind: &str, m: &Mounts, _: &layout::Disk) -> Result<()> {
    let names: &[&str] = if ["proxmox", "vmware"].contains(&kind) { &["storahci"] } else { &["vmbus", "storvsc"] };
    let config = m.config()?;
    let hive = registry::load(&config)?;
    let set = hive.open("Select")?.number("Default").context("Registrierung ohne Startkonfiguration")?;
    for n in names {
        let driver = config.with_file_name(format!("..\\drivers\\{n}.sys"));
        ensure!(driver.exists(), "Treiber {n} fehlt im Image");
        let k = hive.change(&format!("ControlSet{set:03}\\Services\\{n}"))?;
        k.set_number("Start", 0)?;
        match k.change("StartOverride") {
            Ok(k) => k.set_number("0", 0)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Linux stellt nur das Linux-Medium wieder her.
pub fn check_rest(_: &[Job]) -> Result<()> {
    Ok(())
}

pub fn check_empty(d: &Disk) -> Result<()> {
    ensure!(table(d.number)?.is_empty() && d.is_virtual(), "Datenträger {} ist keine leere virtuelle Festplatte", d.number);
    Ok(())
}

// ---------- Ganze Platte schreiben ----------

const BLOCK: usize = 1 << 20;

pub struct Raw<'a> {
    f: Option<File>,
    disk: &'a Disk,
}

impl Drop for Raw<'_> {
    fn drop(&mut self) {
        if self.f.take().is_some() {
            let _ = diskpart(&format!("{}exit\n", select(self.disk.number)));
        }
    }
}

impl<'a> Raw<'a> {
    /// Nimmt die Platte offline: Sonst griffe Windows auf die Partitionen zu,
    /// während sie entstehen.
    pub fn open(disk: &'a Disk, _: &'a Report) -> Result<Self> {
        diskpart(&format!("{}clean\noffline disk noerr\nexit\n", select(disk.number)))?;
        let f = file::open(&disk.path, READ | WRITE, SHARE_KEEP, EXISTING, WRITE_THROUGH)?;
        Ok(Self { f: Some(f), disk })
    }

    fn file(&self) -> Result<&File> {
        self.f.as_ref().context("Datenträger geschlossen")
    }

    pub fn write_at(&self, b: &[u8], at: u64) -> Result<()> {
        Ok(store::write_at(self.file()?, b, at)?)
    }

    /// Liest nach und überschreibt nur Reste: `clean` leert nur die Tabellen.
    pub fn zero(&mut self, mut at: u64, len: u64) -> Result<()> {
        let (end, mut b) = (at + len, vec![0; BLOCK]);
        while at < end {
            let b = &mut b[..(end - at).min(BLOCK as u64) as usize];
            store::read_at(self.file()?, b, at)?;
            if b.iter().any(|b| *b != 0) {
                b.fill(0);
                self.write_at(b, at)?;
            }
            at += b.len() as u64;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        Ok(self.file()?.sync_all()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_table() {
        let mut b = vec![0; 48 + 2 * 144];
        (b[0], b[4], b[8]) = (1, 2, 7);
        let e = &mut b[48..];
        (e[8], e[17], e[24]) = (0x10, 1, 3);
        e[32..48].copy_from_slice(&MSR);
        e[48..64].fill(9);
        let id = [&b"DMIO:ID:"[..], &[9; 16]].concat();
        assert_eq!(entries(&b), [Entry { number: 3, offset: 16, kind: MSR.into(), id }]); // die zweite ist leer
        let d = described(&b);
        let p = &d.partitions[0];
        assert_eq!(
            (&*d.style, d.partitions.len(), p.number, p.size, &*p.gpt_type),
            ("GPT", 1, 3, 256, "e3c9e316-0b5c-4db8-817d-f92df00215ae")
        );
        b[0] = 0;
        assert_eq!(entries(&b)[0].id, [7, 0, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0]);
        assert!(entries(&[]).is_empty());
        let data = |kind: &[u8]| Entry { number: 1, offset: 0, kind: kind.into(), id: vec![] }.holds_data();
        assert!(data(&[7]) && !data(&[0x27]) && !data(&[0xef]) && !data(&MSR));
    }

    #[test]
    fn card_drivers() {
        let inf = "[Version]\r\nClass     = Net ; Karten\r\n[Intel]\r\n%x% = E, PCI\\VEN_8086&DEV_15f3&REV_03\r\n";
        let ids = ["VEN_8086&DEV_15F3".to_owned()];
        assert!(for_card(inf.as_bytes(), &ids));
        let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain(inf.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert!(for_card(&wide, &ids));
        assert!(!for_card(inf.replace("Net", "NetService").as_bytes(), &ids));
        assert!(!for_card(inf.as_bytes(), &["VEN_10EC&DEV_8125".to_owned()]) && !for_card(inf.as_bytes(), &[]));
    }

    #[test]
    fn labels() {
        assert_eq!((label_arg(""), label_arg("Da\"ten")), (String::new(), " label=\"Daten\"".into()));
    }
}
