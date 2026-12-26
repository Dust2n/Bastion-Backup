//! Macht ein Windows startfähig, das unter Linux zurückgespielt wurde. Unter
//! WinPE erledigen das `bcdboot` und die Registrierung von Windows.

use super::{Job, Mounts, part_path};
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
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

/// Wo die Dateien des Startprogramms auf der EFI-Partition liegen.
const BOOT: &str = "EFI/Microsoft/Boot";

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

/// Eine Partition, wie die Startkonfiguration sie nennt.
fn device(part: &[u8; 16], disk: &[u8; 16]) -> Vec<u8> {
    let mut b = vec![0; 16];
    b.extend([6_u32, 0, 0x48, 0].iter().flat_map(|n| n.to_le_bytes()));
    b.extend(part);
    b.extend([0; 8]); // 0: Platte mit GPT
    b.extend(disk);
    b.resize(88, 0);
    b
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
    title: &'a str,
    locale: &'a str,
    windows: &'a str,
}

/// Die Startkonfiguration mit genau einem Windows, wie `bcdboot` sie anlegt.
fn boot_store(esp: &[u8], system: &[u8], n: &Names, loader: &str, resume: &str) -> Tree {
    const MANAGER: &str = "{9dea862c-5cdd-4e70-acc1-f32b344d4795}";
    const GLOBAL: &str = "{7ea2e1ac-2e61-4728-aaa3-896d9d0a9f0e}";
    const LOADERS: &str = "{6efb52bf-1766-41db-a6b3-0ee5eff72bd7}";
    const RESUMES: &str = "{1afa9c49-16ab-4a5c-901b-212802da9460}";
    const DEBUG: &str = "{4636856e-540f-4170-a130-a84776f4c654}";
    const EMS: &str = "{0ce4991b-e6b3-4b16-b23c-5e0d9250e5d9}";
    const MEMORY: &str = "{5189b25c-5558-4bf2-bca4-289b11bd29e2}";
    const HYPERVISOR: &str = "{7ff607e0-4395-11db-b0de-0800200c9a66}";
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
        e.put(0x1100_0001, BINARY, esp.into());
        e.text(0x1200_0002, "\\EFI\\Microsoft\\Boot\\bootmgfw.efi");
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
        e.text(0x1200_0002, &format!("{}\\system32\\winresume.efi", n.windows));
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
        e.text(0x1200_0002, &format!("{}\\system32\\winload.efi", n.windows));
        e.text(0x1200_0004, n.title);
        e.text(0x1200_0005, n.locale);
        e.list(0x1400_0006, &[LOADERS]);
        e.put(0x1600_0060, BINARY, vec![1]);
        e.number(0x1700_0077, 0x1500_0075);
        e.put(0x2100_0001, BINARY, system.into());
        e.text(0x2200_0002, n.windows);
        e.text(0x2300_0003, resume);
        e.number(0x2500_0020, 0);
        e.number(0x2500_00c2, 1);
    });
    t
}

/// Verweist die Buchstaben auf die neuen Partitionen: `C:` bleibt `C:`.
/// Liefert, was nicht ging.
fn letters(h: &mut Hive, m: &Mounts) -> Result<Vec<String>> {
    let k = h.open("MountedDevices")?;
    let mut bad = vec![];
    for (volume, dev) in &m.devices {
        let id = [&b"DMIO:ID:"[..], &guid(&asked(dev, "PART_ENTRY_UUID")?)?].concat();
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
    let esp = m.boot.as_ref().context("keine EFI-Partition")?;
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

    let to = esp.join(BOOT);
    copy(&find(&windows, "Boot/EFI").context("Startprogramm von Windows fehlt im Backup")?, &to)?;
    for more in ["Fonts", "Resources"] {
        if let Some(d) = find(&windows, &format!("Boot/{more}")) {
            copy(&d, &to.join(more))?;
        }
    }
    let program = find(&to, "bootmgfw.efi").context("bootmgfw.efi fehlt im Backup")?;
    // Von hier startet ein PC auch ohne eigenen Eintrag
    fs::create_dir_all(esp.join("EFI/Boot"))?;
    fs::write(esp.join("EFI/Boot/bootx64.efi"), fs::read(program)?)?;

    let disk = guid(&asked(&job.disk.path, "PTUUID")?)?;
    let number = |role: &str| job.plan.iter().position(|p| p.source.role == role).map(|i| i + 1);
    let (esp_no, sys_no) = (number("esp").context("keine EFI-Partition")?, number("system").context("keine Systempartition")?);
    let part = |n| -> Result<Vec<u8>> { Ok(device(&guid(&asked(&part_path(&job.disk.path, n), "PART_ENTRY_UUID")?)?, &disk)) };
    let title = if snap.os_version.starts_with("Windows") { &*snap.os_version } else { "Windows" };
    let folder = format!("\\{}", windows.file_name().unwrap_or_default().to_string_lossy());
    let names = Names { title, locale: &locale, windows: &folder };
    let t = boot_store(&part(esp_no)?, &part(sys_no)?, &names, &new_guid()?, &new_guid()?);
    fs::write(to.join("BCD"), write(&t)?)?;

    // Gelingt das nicht, startet der Rechner über EFI/Boot
    const TITLE: &str = "Windows Boot Manager";
    for l in run("efibootmgr", &[]).unwrap_or_default().lines().filter(|l| l.contains(TITLE)) {
        if let Some(n) = l.strip_prefix("Boot").and_then(|l| l.get(..4)) {
            let _ = run("efibootmgr", &["-q", "-b", n, "-B"]);
        }
    }
    let n = esp_no.to_string();
    let args = ["-q", "-c", "-d", &job.disk.path, "-p", &n, "-L", TITLE, "-l", "\\EFI\\Microsoft\\Boot\\bootmgfw.efi"];
    if let Err(e) = run("efibootmgr", &args) {
        say!(rep, "Hinweis: kein eigener Eintrag im Startmenü der Firmware ({e:#})");
    }
    Ok(())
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
        let n = Names { title: "Windows 11", locale: "de-DE", windows: "\\Windows" };
        let (a, b) = (device(&[1; 16], &[2; 16]), device(&[3; 16], &[2; 16]));
        let h = Hive::new(write(&boot_store(&a, &b, &n, "{a}", "{b}")).unwrap(), &[]).unwrap();
        let at = |o: &str, e: &str| h.value(h.open(&format!("Objects\\{o}\\Elements\\{e}")).unwrap(), "Element").unwrap().unwrap().data;
        assert_eq!((at("{a}", "21000001"), at("{9dea862c-5cdd-4e70-acc1-f32b344d4795}", "11000001")), (b, a));
        assert_eq!(bastion_core::regf::text(&at("{a}", "12000002")), "\\Windows\\system32\\winload.efi");
    }
}
