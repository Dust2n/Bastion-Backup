//! Findet im Linux-Rettungssystem das installierte System und mögliche Ziele.

#[path = "ntfs.rs"]
mod ntfs;

use super::super::os::{Block, as_disk, blocks, format_target, release_exports, tree};
use super::{Blank, Folder, Offline, Place, Share};
use crate::system::{self, run};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::model::zones;
use jiff::ZonedDateTime;
use jiff::tz::TimeZone;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

const SOURCE: &str = "/run/bastion-source";
const TARGET: &str = "/run/bastion-target";
const PROBE: &str = "/run/bastion-probe";
const WINDOWS: &str = "ntfs:";
/// Diese Dateisysteme sichert der Agent auch im laufenden System.
const SAVED: [&str; 6] = ["ext2", "ext3", "ext4", "xfs", "btrfs", "vfat"];

struct Mount {
    at: PathBuf,
    dev: String,
    /// Das Gerät ist solange gegen Schreiben gesperrt.
    locked: bool,
}

/// Eingehängte Dateisysteme in der Reihenfolge, in der sie dazukamen.
#[derive(Default)]
struct Mounts(Vec<Mount>);

impl Mount {
    fn unlock(&self) {
        if self.locked {
            unlock_device(&self.dev);
        }
    }
}

impl Mounts {
    fn add(&mut self, what: &str, at: &Path, kind: &str, options: &str) -> Result<()> {
        fs::create_dir_all(at).or_else(|e| if at.is_dir() { Ok(()) } else { Err(e) })?;
        let kind = if kind.is_empty() { "auto" } else { kind };
        let mut tries = 0;
        while let Err(e) = run("mount", &["-t", kind, "-o", options, "--", what, &at.to_string_lossy()]) {
            // Der Treiber für NTFS lässt eine Platte erst kurz nach dem
            // Aushängen los
            tries += 1;
            ensure!(tries < 40 && e.to_string().contains("exclusively opened"), e);
            sleep(Duration::from_millis(250));
        }
        self.0.push(Mount { at: at.into(), dev: what.into(), locked: false });
        Ok(())
    }

    /// Hängt zum Lesen ein. XFS schreibt sonst auch dabei in sein Journal.
    fn read(&mut self, dev: &str, at: &Path, kind: &str, options: &str) -> Result<()> {
        let locked = run("blockdev", &["--setro", dev]).is_ok();
        // Nach einem Absturz lässt sich das Journal nur beschreibbar nachholen
        self.add(dev, at, kind, options).or_else(|_| {
            unlock_device(dev);
            self.add(dev, at, kind, options)
        })?;
        if let Some(m) = self.0.last_mut() {
            m.locked = locked;
        }
        Ok(())
    }

    /// Wo dieses Gerät eingehängt ist.
    fn place_of(&self, dev: &str) -> Option<PathBuf> {
        self.0.iter().find(|m| m.dev == dev).map(|m| m.at.clone())
    }

    fn close(&mut self) -> Result<()> {
        while let Some(m) = self.0.last() {
            run("umount", &[&m.at.to_string_lossy()])?;
            m.unlock();
            self.0.pop();
        }
        Ok(())
    }
}

impl Drop for Mounts {
    fn drop(&mut self) {
        while let Some(m) = self.0.pop() {
            let at = m.at.to_string_lossy();
            let _ = run("umount", &[&at]).or_else(|_| run("umount", &["-l", &at]));
            m.unlock();
        }
    }
}

fn unlock_device(dev: &str) {
    let _ = run("blockdev", &["--setrw", dev]);
}

pub fn nothing() -> &'static str {
    let all = blocks().unwrap_or_default();
    let has = |k: &str| all.iter().flat_map(Block::all).any(|b| b.fstype == k);
    match () {
        () if has("crypto_LUKS") => "die Festplatte ist verschlüsselt (LUKS). Das kann das Rettungssystem nicht sichern",
        () if has("linux_raid_member") => "das System liegt auf einem Software-RAID. Das kann das Rettungssystem nicht sichern",
        () if has("BitLocker") => "die Festplatte ist mit BitLocker verschlüsselt und nicht entsperrt",
        () => "kein installiertes System gefunden",
    }
}

pub use ntfs::{lock, unlock};

// ---------- System ----------

/// `PRETTY_NAME` des Systems in diesem Ordner.
fn release_name(root: &Path) -> Option<String> {
    let name = |p: &str| system::pretty_name(&fs::read_to_string(root.join(p)).ok()?);
    root.join("etc/fstab").exists().then(|| name("etc/os-release").or_else(|| name("usr/lib/os-release"))).flatten()
}

fn read_only(kind: &str) -> &'static str {
    // Eine Kopie desselben Dateisystems darf schon eingehängt sein
    if kind == "xfs" { "ro,nouuid" } else { "ro" }
}

/// Ort eines Systems: Gerät und bei btrfs der Unterordner dahinter, bei
/// Windows `ntfs:` davor.
pub fn systems() -> Result<Vec<(String, String)>> {
    release_exports();
    let _ = run("vgchange", &["-ay"]);
    let mut out = vec![];
    for b in blocks()?.iter().flat_map(Block::all).filter(|b| SAVED.contains(&&*b.fstype) && b.fstype != "vfat") {
        let mut m = Mounts::default();
        if m.read(&b.path, Path::new(PROBE), &b.fstype, read_only(&b.fstype)).is_err() {
            continue;
        }
        let subs: &[&str] = if b.fstype == "btrfs" { &["", "@", "root"] } else { &[""] };
        if let Some((sub, name)) = subs.iter().find_map(|s| Some((s, release_name(&Path::new(PROBE).join(s))?))) {
            out.push((if sub.is_empty() { b.path.clone() } else { format!("{}|{sub}", b.path) }, name));
        }
    }
    for b in tree()?.iter().filter(|d| d.tran != "usb").flat_map(Block::all).filter(|b| b.fstype == "ntfs") {
        out.extend(ntfs::windows_on(b).map(|name| (format!("{WINDOWS}{}", b.path), name)));
    }
    Ok(out)
}

struct Line<'a> {
    what: &'a str,
    at: String,
    kind: &'a str,
    options: &'a str,
}

/// Weitere Dateisysteme aus der `fstab`, die übergeordneten zuerst.
fn fstab(text: &str) -> Vec<Line<'_>> {
    let mut out = vec![];
    for l in text.lines() {
        let f: Vec<_> = l.split_whitespace().collect();
        let [what, at, kind, ref rest @ ..] = f[..] else { continue };
        let options = rest.first().copied().unwrap_or("defaults");
        let off = options.split(',').any(|o| ["noauto", "bind", "rbind"].contains(&o));
        if what.starts_with('#') || !at.starts_with('/') || at == "/" || off || !(SAVED.contains(&kind) || kind == "auto") {
            continue;
        }
        out.push(Line { what, at: at.trim_end_matches('/').replace("\\040", " "), kind, options });
    }
    out.sort_by_key(|l| l.at.len());
    out
}

fn device(what: &str) -> Option<PathBuf> {
    let what = what.replace('"', "");
    let is_tag = ["UUID=", "LABEL=", "PARTUUID=", "PARTLABEL="].iter().any(|t| what.starts_with(t));
    let path = if is_tag { run("findfs", &[&what]).ok()? } else { what };
    fs::canonicalize(path).ok().filter(|p| p.starts_with("/dev"))
}

pub fn open(at: &str) -> Result<Offline> {
    if let Some(dev) = at.strip_prefix(WINDOWS) {
        return ntfs::open(dev);
    }
    let (dev, sub) = at.split_once('|').unwrap_or((at, ""));
    let root = Path::new(SOURCE);
    let mut m = Mounts::default();
    let kind = blocks()?.iter().flat_map(Block::all).find(|b| b.path == dev).map(|b| b.fstype.clone()).unwrap_or_default();
    let options = if sub.is_empty() { read_only(&kind).to_owned() } else { format!("ro,subvol={sub}") };
    m.read(dev, root, &kind, &options).context("System nicht lesbar")?;
    let mut mounted = HashMap::from([(fs::canonicalize(dev)?, "/".to_owned())]);
    let mut warnings = vec![];
    for l in fstab(&fs::read_to_string(root.join("etc/fstab")).unwrap_or_default()) {
        let Some(d) = device(l.what) else {
            warnings.push(format!("{} ({}) nicht gefunden und nicht enthalten", l.at, l.what));
            continue;
        };
        if mounted.contains_key(&d) {
            let same = l.options.split(',').any(|o| o.starts_with("subvol"));
            if same && !l.at.contains("/.snapshots") {
                warnings.push(format!("{} ist ein eigenes btrfs-Subvolume und nicht enthalten", l.at));
            }
            continue;
        }
        let kind = if l.kind == "auto" { "" } else { l.kind };
        let mut options = read_only(kind).to_owned();
        for o in l.options.split(',').filter(|o| o.starts_with("subvol")) {
            options += &format!(",{o}");
        }
        match m.read(&d.to_string_lossy(), &root.join(l.at.trim_start_matches('/')), kind, &options) {
            Ok(()) => _ = mounted.insert(d, l.at),
            Err(e) => warnings.push(format!("{} nicht lesbar und nicht enthalten: {e:#}", l.at)),
        }
    }
    let machine = system::layout_with(Some(&mounted))?;
    ensure!(
        machine.disks.iter().any(|d| d.system),
        "die Platte mit dem System hat eine Aufteilung, die sich nicht wiederherstellen lässt (zum Beispiel RAID oder ohne Partitionen)"
    );
    let paths = mounted.into_values().map(|k| (k.clone(), root.join(k.trim_start_matches('/')).to_string_lossy().into_owned())).collect();
    let zone = fs::read(root.join("etc/localtime")).or_else(|_| {
        // Eine Verknüpfung mit vollem Pfad zeigt sonst ins Rettungssystem
        let to = fs::read_link(root.join("etc/localtime"))?;
        fs::read(root.join(to.strip_prefix("/").unwrap_or(&to)))
    });
    let zone = zone.ok().and_then(|b| TimeZone::tzif("", &b).ok()).unwrap_or(TimeZone::UTC);
    Ok(Offline {
        machine,
        hostname: fs::read_to_string(root.join("etc/hostname")).unwrap_or_default().trim().into(),
        version: release_name(root).unwrap_or_else(|| "Linux".into()),
        zones: zones(&ZonedDateTime::now().with_time_zone(zone)),
        now: None,
        paths,
        warnings,
        mounts: Box::new(m),
    })
}

// ---------- Ziele ----------

pub fn places(src: &Offline) -> Result<Vec<Place>> {
    const FORMATS: [&str; 8] = ["ntfs", "exfat", "vfat", "ext4", "ext3", "ext2", "xfs", "btrfs"];
    let parts = || src.machine.disks.iter().flat_map(|d| &d.partitions).flat_map(bastion_core::layout::Partition::all);
    let mut out: Vec<Place> = vec![];
    for d in tree()? {
        for b in d.all().into_iter().filter(|b| FORMATS.contains(&&*b.fstype) && b.bytes() >= super::GIB) {
            // Ein Volume von Windows erkennt man daran, wo es eingehängt ist
            let at = src.mounts.downcast_ref::<Mounts>().and_then(|m| m.place_of(&b.path));
            let key = src.paths.iter().find(|(_, d)| at.as_ref().is_some_and(|a| a == Path::new(d))).map(|(k, _)| k);
            let mine = |p: &&bastion_core::layout::Partition| Some(&p.volume) == key || !p.uuid.is_empty() && p.uuid == b.uuid;
            let here = parts().find(|p| !p.volume.is_empty() && mine(p));
            if here.is_some_and(|p| p.role == "system") || out.iter().any(|p| p.at == b.path) {
                continue;
            }
            out.push(Place {
                at: b.path.clone(),
                key: here.map(|p| p.volume.clone()),
                label: b.label.clone(),
                fs: b.fstype.clone(),
                size: b.bytes(),
                free: None,
                usb: d.tran == "usb",
            });
        }
    }
    Ok(out)
}

pub fn formattable() -> Result<Vec<Blank>> {
    let one = |(i, d): (usize, Block)| {
        let content: Vec<_> = d.all().iter().filter(|b| !b.fstype.is_empty()).map(|b| format!("{} {}", b.label, b.fstype)).collect();
        let medium = d.all().iter().any(|b| b.fstype == "iso9660" || ["Ventoy", "VTOYEFI"].contains(&&*b.label));
        // Das zu sichernde System ist schon eingehängt
        if !d.is_disk() || d.bytes() < super::GIB || medium || d.in_use() {
            return None;
        }
        let (usb, empty) = (d.tran == "usb", d.is_blank());
        let content = match content.len() {
            _ if empty => "keine Partition".into(),
            0 => format!("{} Partition(en)", d.all().len() - 1),
            _ => content.join(", "),
        };
        let ok = usb || empty;
        ok.then(|| Blank { disk: as_disk(i, d), usb, content: content.trim().into() })
    };
    Ok(tree()?.into_iter().enumerate().filter_map(one).collect())
}

pub fn format(b: &Blank) -> Result<Place> {
    let at = format_target(&b.disk)?;
    Ok(Place { at, key: None, label: "Backup".into(), fs: "exfat".into(), size: b.disk.size, free: None, usb: b.usb })
}

/// Hängt ein Volume aus, damit es als Ziel beschreibbar wird.
pub fn release(src: &mut Offline, key: &str) -> Result<()> {
    let Some(dir) = src.paths.remove(key) else { return Ok(()) };
    run("umount", &[&dir])?;
    if let Some(m) = src.mounts.downcast_mut::<Mounts>()
        && let Some(i) = m.0.iter().position(|m| m.at == Path::new(&dir))
    {
        m.0.remove(i).unlock();
    }
    Ok(())
}

fn mounted(what: &str, kind: &str, options: &str) -> Result<Folder> {
    let mut m = Mounts::default();
    m.add(what, Path::new(TARGET), kind, options)?;
    Ok(Folder { path: TARGET.into(), hold: Box::new(m) })
}

pub fn attach(p: &Place) -> Result<Folder> {
    let ntfs = p.fs == "ntfs";
    let (kind, options) = if ntfs { ("ntfs-3g", "rw,noatime,big_writes") } else { (&*p.fs, "rw") };
    let hint = if ntfs { ". Wurde die Platte unter Windows nicht sicher entfernt, dort einmal anschließen und auswerfen" } else { "" };
    let text = || format!("{} lässt sich nicht beschreiben{hint}", p.at);
    let f = mounted(&p.at, kind, options).with_context(text)?;
    // Ist Windows darauf im Ruhezustand, wird sie nur zum Lesen eingehängt
    let state = rustix::fs::statvfs(&f.path)?;
    ensure!(!state.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY), "{}", text());
    Ok(f)
}

pub fn free(p: &Path) -> Option<i64> {
    let s = rustix::fs::statvfs(p).ok()?;
    i64::try_from(s.f_bavail * s.f_frsize).ok()
}

pub fn connect(s: &Share, user: &str, password: &str, write: bool) -> Result<Folder> {
    let mode = if write { "rw" } else { "ro" };
    let (what, dir) = match s {
        Share::Nfs(a) => return mounted(a, "nfs", &format!("{mode},nolock,soft,timeo=600")),
        Share::Smb(server, share, dir) => (format!("//{server}/{share}"), dir),
    };
    // Das Passwort soll in keiner Prozessliste stehen
    ensure!(!password.contains(['\n', '\r']) && !user.contains(['\n', '\r']), "Zugangsdaten ungültig");
    let (domain, name) = user.split_once('\\').unwrap_or(("", user));
    let login = PathBuf::from("/run/bastion/freigabe");
    let domain = if domain.is_empty() { String::new() } else { format!("domain={domain}\n") };
    system::write_private(&login, format!("username={name}\npassword={password}\n{domain}").as_bytes())?;
    let r = mounted(&what, "cifs", &format!("{mode},credentials={},iocharset=utf8", login.display()));
    let _ = fs::remove_file(&login);
    let mut f = r?;
    f.path.push(dir);
    if !f.path.is_dir() {
        bail!("Ordner {dir} ist nicht vorhanden");
    }
    Ok(f)
}

/// Danach kann man eine USB-Platte abziehen.
pub fn detach(mut f: Folder) -> Result<()> {
    f.hold.downcast_mut::<Mounts>().map_or(Ok(()), Mounts::close)
}

#[cfg(test)]
mod tests {
    #[test]
    fn more_mounts() {
        let t = "# x\nUUID=1 / ext4 defaults 0 1\nUUID=2 /srv/a\\040b xfs noatime 0 2\n/dev/sdb1 /boot ext4\nUUID=3 none swap sw\n\
            nas:/x /mnt nfs defaults\nUUID=4 /usb vfat noauto\n/a /b none bind\nUUID=5 /home btrfs subvol=@home,compress 0 0";
        let l: Vec<_> = super::fstab(t).iter().map(|l| format!("{} {} {} {}", l.what, l.at, l.kind, l.options)).collect();
        assert_eq!(l, ["/dev/sdb1 /boot ext4 defaults", "UUID=5 /home btrfs subvol=@home,compress", "UUID=2 /srv/a b xfs noatime"]);
    }
}
