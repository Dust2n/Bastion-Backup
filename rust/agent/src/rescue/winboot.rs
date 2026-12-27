//! Macht ein Windows startfähig, das unter Linux zurückgespielt wurde. Unter
//! WinPE erledigen das `bcdboot` und die Registrierung von Windows.

use super::{Job, Mounts, acl, part_path, set_acl};
use crate::report::Report;
use crate::rescue::{BOOT_LOG, forget_failed_boots};
use crate::say;
use crate::system::run;
use anyhow::{Context, Result, ensure};
use bastion_core::model::Snapshot;
use bastion_core::random;
use bastion_core::regf::{BINARY, Hive, LIST, NUMBER, TEXT, Tree, utf16, write};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

/// Wo die Dateien des Startprogramms auf der EFI-Partition liegen.
const BOOT: &str = "EFI/Microsoft/Boot";

/// Startcode für eine Platte mit MBR, gebaut aus `mbr.asm`.
#[rustfmt::skip]
const MBR_CODE: [u8; 159] = [
    0xfa, 0x31, 0xc0, 0x8e, 0xd0, 0xbc, 0x00, 0x7c, 0x8e, 0xd8, 0x8e, 0xc0, 0xfb, 0xfc, 0x89, 0xe6, 0xbf, 0x00, 0x06, 0xb9,
    0x00, 0x01, 0xf3, 0xa5, 0xea, 0x1d, 0x06, 0x00, 0x00, 0xbe, 0xbe, 0x07, 0xb1, 0x04, 0xf6, 0x04, 0x80, 0x75, 0x07, 0x83,
    0xc6, 0x10, 0xe2, 0xf6, 0xeb, 0x2c, 0x66, 0x8b, 0x44, 0x08, 0x66, 0xa3, 0x78, 0x06, 0xbf, 0x05, 0x00, 0x56, 0xbe, 0x70,
    0x06, 0xb4, 0x42, 0xcd, 0x13, 0x5e, 0x73, 0x09, 0x30, 0xe4, 0xcd, 0x13, 0x4f, 0x75, 0xee, 0xeb, 0x0d, 0x81, 0x3e, 0xfe,
    0x7d, 0x55, 0xaa, 0x75, 0x05, 0xea, 0x00, 0x7c, 0x00, 0x00, 0xbe, 0x80, 0x06, 0xac, 0x84, 0xc0, 0x74, 0x09, 0xb4, 0x0e,
    0xbb, 0x07, 0x00, 0xcd, 0x10, 0xeb, 0xf2, 0xcd, 0x18, 0xf4, 0xeb, 0xfb, 0x10, 0x00, 0x01, 0x00, 0x00, 0x7c, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4b, 0x65, 0x69, 0x6e, 0x20, 0x42, 0x65, 0x74, 0x72, 0x69, 0x65, 0x62,
    0x73, 0x73, 0x79, 0x73, 0x74, 0x65, 0x6d, 0x20, 0x67, 0x65, 0x66, 0x75, 0x6e, 0x64, 0x65, 0x6e, 0x0d, 0x0a, 0x00,
];

/// Kennung in der Reihenfolge, in der Windows sie speichert: Die ersten drei
/// Zahlen stehen verkehrt herum.
fn guid(text: &str) -> Result<[u8; 16]> {
    let hex: String = text.trim().chars().filter(|c| *c != '-').collect();
    ensure!(hex.len() == 32 && hex.is_ascii(), "Kennung {text:?} unbekannt");
    let mut b = [0; 16];
    for (i, x) in b.iter_mut().enumerate() {
        *x = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)?;
    }
    b[..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    Ok(b)
}

fn asked(dev: &str, field: &str) -> Result<String> {
    // udev trägt neue Partitionen erst nach einem Moment ein
    for _ in 0..20 {
        let s = run("blkid", &["-p", "-o", "value", "-s", field, dev]).unwrap_or_default();
        if !s.trim().is_empty() {
            return Ok(s.trim().into());
        }
        sleep(Duration::from_millis(250));
    }
    anyhow::bail!("{dev}: {field} nicht lesbar")
}

/// Findet Dateien wie Windows, ohne auf Groß- und Kleinschreibung zu achten.
pub fn find(dir: &Path, rel: &str) -> Option<PathBuf> {
    rel.split('/').try_fold(dir.to_owned(), |d, part| {
        let mut all = fs::read_dir(d).ok()?.flatten();
        all.find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(part)).map(|e| e.path())
    })
}

pub fn hive(config: &Path, name: &str) -> Result<(PathBuf, Hive)> {
    let p = find(config, name).with_context(|| format!("{name} fehlt im Backup"))?;
    let log = |e: &str| find(config, &format!("{name}.{e}")).and_then(|p| fs::read(p).ok()).unwrap_or_default();
    let h = Hive::new(fs::read(&p)?, &[log("LOG1"), log("LOG2")]).context(name.to_owned())?;
    Ok((p, h))
}

/// Schreibt an Ort und Stelle: So bleiben die Rechte der Datei.
fn store(p: &Path, b: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new().write(true).open(p)?;
    f.write_all(b)?;
    Ok(f.sync_all()?)
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)?.flatten() {
        let to = to.join(e.file_name());
        if e.path().is_dir() {
            copy(&e.path(), &to)?;
        } else {
            fs::write(&to, fs::read(e.path())?).with_context(|| to.display().to_string())?;
        }
    }
    Ok(())
}

/// Wie Windows eine Partition wiedererkennt.
#[derive(Clone, Copy)]
enum Place {
    Gpt { part: [u8; 16], disk: [u8; 16] },
    Mbr { offset: u64, signature: u32 },
}

impl Place {
    fn of(dev: &str) -> Result<Self> {
        // Bei MBR heißt eine Partition nach der Kennung der Platte: `1234abcd-01`
        let id = asked(dev, "PART_ENTRY_UUID")?;
        if asked(dev, "PART_ENTRY_SCHEME")? == "dos" {
            let signature = u32::from_str_radix(id.split('-').next().unwrap_or_default(), 16)?;
            return Ok(Self::Mbr { offset: asked(dev, "PART_ENTRY_OFFSET")?.parse::<u64>()? * 512, signature });
        }
        let disk = dev.trim_end_matches(|c: char| c.is_ascii_digit());
        let disk = disk.strip_suffix('p').filter(|d| d.ends_with(|c: char| c.is_ascii_digit())).unwrap_or(disk);
        Ok(Self::Gpt { part: guid(&id)?, disk: guid(&asked(disk, "PTUUID")?)? })
    }

    /// Für die Startkonfiguration.
    fn device(self) -> Vec<u8> {
        let mut b = vec![0; 16];
        b.extend([6_u32, 0, 0x48, 0].iter().flat_map(|n| n.to_le_bytes()));
        match self {
            Self::Gpt { part, disk } => {
                b.extend(part);
                b.extend([0; 8]);
                b.extend(disk);
            }
            Self::Mbr { offset, signature } => {
                b.extend(offset.to_le_bytes());
                b.extend([0; 12]);
                b.extend(1_u32.to_le_bytes());
                b.extend(signature.to_le_bytes());
            }
        }
        b.resize(88, 0);
        b
    }

    /// Für die Laufwerksbuchstaben.
    fn mounted(self) -> Vec<u8> {
        match self {
            Self::Gpt { part, .. } => [&b"DMIO:ID:"[..], &part].concat(),
            Self::Mbr { offset, signature } => [&signature.to_le_bytes()[..], &offset.to_le_bytes()].concat(),
        }
    }
}

fn new_guid() -> Result<String> {
    let mut b: [u8; 16] = random()?;
    b[6] = b[6] & 0xf | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h = bastion_core::hex(&b);
    Ok(format!("{{{}-{}-{}-{}-{}}}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
}

struct Entry<'a>(&'a mut Tree);

impl Entry<'_> {
    fn put(&mut self, id: u32, kind: u32, data: Vec<u8>) {
        self.0.key("Elements").key(&format!("{id:08x}")).set("Element", kind, data);
    }

    fn text(&mut self, id: u32, s: &str) {
        self.put(id, TEXT, utf16(s));
    }

    fn list(&mut self, id: u32, ids: &[&str]) {
        self.put(id, LIST, ids.iter().flat_map(|i| utf16(i)).chain([0, 0]).collect());
    }

    fn number(&mut self, id: u32, n: u64) {
        self.put(id, BINARY, n.to_le_bytes().to_vec());
    }
}

struct Names<'a> {
    uefi: bool,
    title: &'a str,
    locale: &'a str,
    windows: &'a str,
}

/// Die Startkonfiguration mit genau einem Windows, wie `bcdboot` sie anlegt.
fn boot_store(start: &[u8], system: &[u8], n: &Names, loader: &str, resume: &str) -> Tree {
    const MANAGER: &str = "{9dea862c-5cdd-4e70-acc1-f32b344d4795}";
    const GLOBAL: &str = "{7ea2e1ac-2e61-4728-aaa3-896d9d0a9f0e}";
    const LOADERS: &str = "{6efb52bf-1766-41db-a6b3-0ee5eff72bd7}";
    const RESUMES: &str = "{1afa9c49-16ab-4a5c-901b-212802da9460}";
    const DEBUG: &str = "{4636856e-540f-4170-a130-a84776f4c654}";
    const EMS: &str = "{0ce4991b-e6b3-4b16-b23c-5e0d9250e5d9}";
    const MEMORY: &str = "{5189b25c-5558-4bf2-bca4-289b11bd29e2}";
    const HYPERVISOR: &str = "{7ff607e0-4395-11db-b0de-0800200c9a66}";
    let ext = if n.uefi { "efi" } else { "exe" };
    let mut t = Tree { name: "NewStoreRoot".into(), ..Tree::default() };
    let d = t.key("Description");
    d.set("KeyName", TEXT, utf16("BCD00000000"));
    for name in ["System", "TreatAsSystem"] {
        d.set(name, NUMBER, 1_u32.to_le_bytes().to_vec());
    }
    let mut object = |id: &str, kind: u32, fill: &dyn Fn(&mut Entry)| {
        let o = t.key("Objects").key(id);
        o.key("Description").set("Type", NUMBER, kind.to_le_bytes().to_vec());
        o.key("Elements");
        fill(&mut Entry(o));
    };
    object(EMS, 0x2010_0000, &|e| e.put(0x1600_0020, BINARY, vec![0]));
    object(DEBUG, 0x2010_0000, &|e| e.number(0x1500_0011, 4));
    object(MEMORY, 0x2010_0000, &|_| {});
    object(GLOBAL, 0x2010_0000, &|e| e.list(0x1400_0006, &[DEBUG, EMS, MEMORY]));
    object(HYPERVISOR, 0x2020_0003, &|e| {
        e.number(0x2500_00f3, 0);
        e.number(0x2500_00f4, 1);
        e.number(0x2500_00f5, 115_200);
    });
    object(LOADERS, 0x2020_0003, &|e| e.list(0x1400_0006, &[GLOBAL, HYPERVISOR]));
    object(RESUMES, 0x2020_0004, &|e| e.list(0x1400_0006, &[GLOBAL]));
    object(MANAGER, 0x1010_0002, &|e| {
        e.put(0x1100_0001, BINARY, start.into());
        if n.uefi {
            e.text(0x1200_0002, "\\EFI\\Microsoft\\Boot\\bootmgfw.efi");
        }
        e.text(0x1200_0004, "Windows Boot Manager");
        e.text(0x1200_0005, n.locale);
        e.list(0x1400_0006, &[GLOBAL]);
        e.text(0x2300_0003, loader);
        e.text(0x2300_0006, resume);
        e.list(0x2400_0001, &[loader]);
        e.number(0x2500_0004, 30);
    });
    object(resume, 0x1020_0004, &|e| {
        e.put(0x1100_0001, BINARY, system.into());
        e.text(0x1200_0002, &format!("{}\\system32\\winresume.{ext}", n.windows));
        e.text(0x1200_0004, "Windows Resume Application");
        e.text(0x1200_0005, n.locale);
        e.list(0x1400_0006, &[RESUMES]);
        e.put(0x1600_0060, BINARY, vec![1]);
        e.number(0x1700_0077, 0x1500_0075);
        e.put(0x2100_0001, BINARY, system.into());
        e.text(0x2200_0002, "\\hiberfil.sys");
        e.number(0x2500_0008, 1);
    });
    object(loader, 0x1020_0003, &|e| {
        e.put(0x1100_0001, BINARY, system.into());
        e.text(0x1200_0002, &format!("{}\\system32\\winload.{ext}", n.windows));
        e.text(0x1200_0004, n.title);
        e.text(0x1200_0005, n.locale);
        e.list(0x1400_0006, &[LOADERS]);
        e.put(0x1600_0060, BINARY, vec![1]);
        e.number(0x1700_0077, 0x1500_0075);
        e.put(0x2100_0001, BINARY, system.into());
        e.text(0x2200_0002, n.windows);
        e.text(0x2300_0003, resume);
        // Server schützen alle Programme vor Code im Datenbereich und zeigen
        // das alte Startmenü
        let server = n.title.contains("Server");
        e.number(0x2500_0020, u64::from(server));
        if !server {
            e.number(0x2500_00c2, 1);
        }
    });
    t
}

/// Verweist die Buchstaben auf die neuen Partitionen: `C:` bleibt `C:`.
/// Liefert, was nicht ging.
fn letters(h: &mut Hive, m: &Mounts) -> Result<Vec<String>> {
    let k = h.open("MountedDevices")?;
    let mut bad = vec![];
    for (volume, dev) in &m.devices {
        let id = Place::of(dev)?.mounted();
        let name = format!("\\DosDevices\\{}", volume.to_uppercase());
        if h.replace(k, &name, &id)? {
            continue;
        }
        // Der Eintrag beschreibt eine Platte mit MBR und ist kürzer. Bleibt er
        // stehen, gilt der Buchstabe als vergeben
        let _ = h.rename(k, &name, &name.replace(':', "_"))?;
        bad.push(volume.clone());
    }
    Ok(bad)
}

pub fn make_bootable(job: &Job, m: &Mounts, rep: &Report, snap: &Snapshot) -> Result<()> {
    let system = job.source.partitions.iter().find(|p| p.role == "system").context("keine Systempartition im Plan")?;
    let root = m.dirs.get(&system.volume).context("Windows nicht eingehängt")?;
    let start = m.boot.as_ref().context("keine Startpartition im Plan")?;
    let windows = find(root, "Windows").context("Windows fehlt im Backup")?;
    let config = find(&windows, "System32/config").context("Registrierung fehlt im Backup")?;

    let (path, mut h) = hive(&config, "SYSTEM")?;
    match letters(&mut h, m) {
        Ok(bad) if bad.is_empty() => {}
        Ok(bad) => say!(rep, "Hinweis: Windows vergibt den Buchstaben für {} neu", bad.join(", ")),
        Err(e) => say!(rep, "Warnung: Laufwerksbuchstaben konnten nicht übernommen werden ({e:#})"),
    }
    let set = h.open("Select").and_then(|k| h.number(k, "Current")).ok().flatten().unwrap_or(1);
    let languages = h.open(&format!("ControlSet{set:03}\\Control\\MUI\\UILanguages")).and_then(|k| h.keys(k));
    let locale = languages.ok().and_then(|k| h.key_name(*k.first()?).ok()).unwrap_or_else(|| "en-US".into());
    store(&path, h.bytes())?;

    // Zeigt auf die alte Wiederherstellungspartition, siehe WinPE
    if let Some(p) = find(&windows, "System32/Recovery/ReAgent.xml") {
        let _ = fs::remove_file(p);
    }
    if let Some(p) = find(&windows, BOOT_LOG) {
        let _ = forget_failed_boots(&p);
    }

    let place = |role: &str| -> Result<Place> {
        let i = job.plan.iter().position(|p| p.source.role == role).with_context(|| format!("keine Partition {role} im Plan"))?;
        Place::of(&part_path(&job.disk.path, i + 1))
    };
    let first = job.start().context("keine Startpartition im Plan")?;
    let title = if snap.os_version.starts_with("Windows") { &*snap.os_version } else { "Windows" };
    let folder = format!("\\{}", windows.file_name().unwrap_or_default().to_string_lossy());
    let names = Names { uefi: job.source.style == "gpt", title, locale: &locale, windows: &folder };
    let store = boot_store(&place(&job.plan[first].source.role)?.device(), &place("system")?.device(), &names, &new_guid()?, &new_guid()?);
    let store = write(&store)?;
    if names.uefi {
        return start_uefi(job, first + 1, start, &windows, &store, rep);
    }
    start_bios(job, first + 1, start, &windows, &store)
}

fn start_uefi(job: &Job, number: usize, esp: &Path, windows: &Path, store: &[u8], rep: &Report) -> Result<()> {
    let to = esp.join(BOOT);
    copy(&find(windows, "Boot/EFI").context("Startprogramm von Windows fehlt im Backup")?, &to)?;
    for more in ["Fonts", "Resources"] {
        if let Some(d) = find(windows, &format!("Boot/{more}")) {
            copy(&d, &to.join(more))?;
        }
    }
    let program = find(&to, "bootmgfw.efi").context("bootmgfw.efi fehlt im Backup")?;
    // Von hier startet ein PC auch ohne eigenen Eintrag
    fs::create_dir_all(esp.join("EFI/Boot"))?;
    fs::write(esp.join("EFI/Boot/bootx64.efi"), fs::read(program)?)?;
    fs::write(to.join("BCD"), store)?;

    // Gelingt das nicht, startet der Rechner über EFI/Boot
    const TITLE: &str = "Windows Boot Manager";
    for l in run("efibootmgr", &[]).unwrap_or_default().lines().filter(|l| l.contains(TITLE)) {
        if let Some(n) = l.strip_prefix("Boot").and_then(|l| l.get(..4)) {
            let _ = run("efibootmgr", &["-q", "-b", n, "-B"]);
        }
    }
    let n = number.to_string();
    let args = ["-q", "-c", "-d", &job.disk.path, "-p", &n, "-L", TITLE, "-l", "\\EFI\\Microsoft\\Boot\\bootmgfw.efi"];
    if let Err(e) = run("efibootmgr", &args) {
        say!(rep, "Hinweis: kein eigener Eintrag im Startmenü der Firmware ({e:#})");
    }
    Ok(())
}

/// Alter BIOS-Modus: Startcode der Platte → Startcode der aktiven Partition →
/// `bootmgr` → Windows.
fn start_bios(job: &Job, number: usize, root: &Path, windows: &Path, store: &[u8]) -> Result<()> {
    let from = find(windows, "Boot/PCAT").context("Startprogramm von Windows für den BIOS-Modus fehlt im Backup")?;
    let to = root.join("Boot");
    // Mit den Rechten des Originals, sonst dürfte jeder sie ändern
    let folder = acl(&from);
    let new_dir = |d: &Path| -> Result<()> {
        fs::create_dir_all(d)?;
        set_acl(d, &folder)
    };
    new_dir(&to)?;
    hide(&to)?;
    let put = |from: &Path, to: &Path| -> Result<()> {
        fs::write(to, fs::read(from)?).with_context(|| to.display().to_string())?;
        set_acl(to, &acl(from))
    };
    for e in fs::read_dir(&from)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // Diese beiden sucht der Startcode ganz oben
        if let Some(n) = ["bootmgr", "BOOTNXT"].into_iter().find(|n| n.eq_ignore_ascii_case(&name)) {
            put(&e.path(), &root.join(n))?;
            hide(&root.join(n))?;
        } else if !e.path().is_dir() {
            put(&e.path(), &to.join(name))?;
        }
    }
    ensure!(root.join("bootmgr").exists(), "bootmgr fehlt im Backup");
    let folders = fs::read_dir(&from)?.flatten().filter(|e| e.path().is_dir()).map(|e| e.path());
    for d in folders.chain(["Fonts", "Resources"].iter().filter_map(|n| find(windows, &format!("Boot/{n}")))) {
        let to = to.join(d.file_name().unwrap_or_default());
        new_dir(&to)?;
        for e in fs::read_dir(&d)?.flatten() {
            if e.path().is_dir() {
                copy(&e.path(), &to.join(e.file_name()))?;
            } else {
                put(&e.path(), &to.join(e.file_name()))?;
            }
        }
    }
    let bcd = to.join("BCD");
    fs::write(&bcd, store)?;
    set_acl(&bcd, &acl(&find(windows, "System32/config/SYSTEM").context("SYSTEM")?))?;

    let dev = part_path(&job.disk.path, number);
    let Place::Mbr { offset, .. } = Place::of(&dev)? else { anyhow::bail!("{dev} liegt nicht auf einer Platte mit MBR") };
    let code = boot_code(windows)?;
    let f = OpenOptions::new().read(true).write(true).open(&dev)?;
    let mut sector = [0; 512];
    f.read_exact_at(&mut sector, 0)?;
    let code = with_geometry(&code, &sector, offset / 512)?;
    f.write_all_at(&code, 0)?;
    // NTFS hebt den ersten Sektor hinter dem Dateisystem noch einmal auf
    let sectors = u64::from_le_bytes(sector[0x28..0x30].try_into()?);
    f.write_all_at(&code[..512], sectors * 512)?;
    f.sync_all()?;

    let f = OpenOptions::new().write(true).open(&job.disk.path)?;
    let mut code = [0; 440]; // dahinter Kennung und Partitionen
    code[..MBR_CODE.len()].copy_from_slice(&MBR_CODE);
    f.write_all_at(&code, 0)?;
    Ok(f.sync_all()?)
}

/// Versteckt eine Datei des Systems, wie es Windows macht.
fn hide(p: &Path) -> Result<()> {
    const READ_ONLY_HIDDEN_SYSTEM: u32 = 0x7;
    let b = READ_ONLY_HIDDEN_SYSTEM.to_le_bytes();
    Ok(rustix::fs::setxattr(p, "system.ntfs_attrib", &b, rustix::fs::XattrFlags::empty())?)
}

const BOOT_SECTORS: usize = 16 * 512;

/// Den Startcode für NTFS bringt Windows mit, um Laufwerke zu formatieren.
fn boot_code(windows: &Path) -> Result<Vec<u8>> {
    let files = ["System32/untfs.dll", "System32/ReAgent.dll"].iter().filter_map(|n| fs::read(find(windows, n)?).ok());
    files.into_iter().find_map(|b| find_boot_code(&b).map(<[u8]>::to_vec)).context("Startcode für NTFS fehlt im Backup")
}

fn find_boot_code(b: &[u8]) -> Option<&[u8]> {
    let name: Vec<u8> = std::iter::once(7).chain("BOOTMGR".encode_utf16()).flat_map(u16::to_le_bytes).collect();
    let mut all = b.windows(11).enumerate().filter(|(_, w)| w == b"\xeb\x52\x90NTFS    ").map(|(i, _)| i);
    all.find_map(|i| b.get(i..i + BOOT_SECTORS).filter(|c| c[510..512] == [0x55, 0xaa] && c[512..].starts_with(&name)))
}

/// Setzt den Startcode vor ein Dateisystem. Dessen Maße bleiben.
fn with_geometry(code: &[u8], sector: &[u8; 512], start: u64) -> Result<Vec<u8>> {
    ensure!(&sector[3..11] == b"NTFS    " && sector[11..13] == [0, 2], "Startpartition nicht lesbar");
    let mut b = code.to_vec();
    b[11..0x54].copy_from_slice(&sector[11..0x54]);
    b[0x18..0x1a].copy_from_slice(&63_u16.to_le_bytes());
    b[0x1a..0x1c].copy_from_slice(&255_u16.to_le_bytes());
    b[0x1c..0x20].copy_from_slice(&u32::try_from(start)?.to_le_bytes());
    Ok(b)
}

/// Treiber für die virtuelle Hardware der neuen VM: Sie müssen schon beim
/// Start von Windows laufen.
pub fn prepare_guest(kind: &str, root: &Path) -> Result<()> {
    let names: &[&str] = if ["proxmox", "vmware"].contains(&kind) { &["storahci"] } else { &["vmbus", "storvsc"] };
    let sys = find(root, "Windows/System32").context("Windows fehlt im Backup")?;
    let (path, mut h) = hive(&sys.join("config"), "SYSTEM")?;
    let set = h.number(h.open("Select")?, "Default")?.context("Registrierung ohne Startkonfiguration")?;
    for n in names {
        ensure!(find(&sys, &format!("drivers/{n}.sys")).is_some(), "Treiber {n} fehlt im Image");
        let service = format!("ControlSet{set:03}\\Services\\{n}");
        let k = h.open(&service)?;
        ensure!(h.replace(k, "Start", &[0; 4])?, "Treiber {n} lässt sich nicht einschalten");
        if let Ok(k) = h.open(&format!("{service}\\StartOverride")) {
            h.replace(k, "0", &[0; 4])?;
        }
    }
    store(&path, h.bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        let g = guid("210305ec-8963-41c9-bc86-3ec68dd3db2c").unwrap();
        assert_eq!(bastion_core::hex(&g), "ec0503216389c941bc863ec68dd3db2c");
        assert!(guid("kurz").is_err());
        let n = new_guid().unwrap();
        assert!(n.len() == 38 && guid(n.trim_matches(['{', '}'])).is_ok());
    }

    #[test]
    fn store_with_one_windows() {
        let n = Names { uefi: true, title: "Windows 11", locale: "de-DE", windows: "\\Windows" };
        let (a, b) = ([1, 3]).map(|n| Place::Gpt { part: [n; 16], disk: [2; 16] }.device()).into();
        let h = Hive::new(write(&boot_store(&a, &b, &n, "{a}", "{b}")).unwrap(), &[]).unwrap();
        let at = |o: &str, e: &str| h.value(h.open(&format!("Objects\\{o}\\Elements\\{e}")).unwrap(), "Element").unwrap().unwrap().data;
        assert_eq!((at("{a}", "21000001"), at("{9dea862c-5cdd-4e70-acc1-f32b344d4795}", "11000001")), (b, a));
        assert_eq!(bastion_core::regf::text(&at("{a}", "12000002")), "\\Windows\\system32\\winload.efi");
    }
    #[test]
    fn places_on_mbr() {
        let p = Place::Mbr { offset: 1 << 20, signature: 0x1234_abcd };
        assert_eq!(bastion_core::hex(&p.mounted()), "cdab34120000100000000000");
        let d = p.device();
        assert_eq!((d.len(), &d[32..40], &d[52..60]), (88, &(1_u64 << 20).to_le_bytes()[..], &[1, 0, 0, 0, 0xcd, 0xab, 0x34, 0x12][..]));
    }

    #[test]
    fn code_for_ntfs() {
        let mut code = vec![0xaa; BOOT_SECTORS];
        code[..11].copy_from_slice(b"\xeb\x52\x90NTFS    ");
        code[510] = 0x55;
        let old = [&b"xx"[..], &code].concat(); // ein anderes Startprogramm
        assert!(find_boot_code(&old).is_none());
        code[512..528].copy_from_slice(b"\x07\0B\0O\0O\0T\0M\0G\0R\0");
        assert!(find_boot_code(&code[..8000]).is_none());
        assert_eq!(find_boot_code(&[&old[..], &code, b"yy"].concat()).unwrap(), code);

        let mut sector = [0x11; 512];
        assert!(with_geometry(&code, &sector, 2048).is_err());
        sector[..13].copy_from_slice(b"\xeb\x52\x90NTFS    \0\x02");
        let new = with_geometry(&code, &sector, 2048).unwrap();
        assert_eq!((new.len(), new[0x1c..0x20] == [0, 8, 0, 0], new[0x28], new[0x54]), (BOOT_SECTORS, true, 0x11, 0xaa));
    }
}
