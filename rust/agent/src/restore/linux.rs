//! Schreibt in einen Ordner von Linux, samt Besitzer, Rechten und erweiterten
//! Attributen.
//!
//! Der Baum nennt Ordner immer vor ihrem Inhalt. Deshalb genügt ein Stapel
//! der gerade offenen Ordner: Jeder Name wird nur in dem Ordner angelegt,
//! der dort offen ist. Ein gefälschter Pfad (`../`, Verknüpfungen) kann
//! nicht aus dem Ziel herausführen.

use super::{Content, Existing, Out, Rights, Sink, below, other_name, plain};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::model::{Kind, Node};
use rustix::fs::{
    AtFlags, FileType, Gid, Mode, OFlags, Timespec, Timestamps, Uid, XattrFlags, chownat, fchmod, fchown, fsetxattr, futimens, linkat,
    lsetxattr, mkdirat, mknodat, openat, renameat, statat, symlinkat, unlinkat, utimensat,
};
use rustix::io::Errno;
use std::fs::{self, File};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;

struct Dir {
    rel: String,
    fd: OwnedFd,
    times: Option<Timestamps>,
}

pub struct Target {
    stack: Vec<Dir>,
    rights: Rights,
    existing: Existing,
    /// Zeiten der Ordner erhalten, in die nachträglich etwas kommt.
    late: bool,
}

fn times(n: &Node) -> Timestamps {
    let ts = |ns: i64| Timespec { tv_sec: ns.div_euclid(1_000_000_000), tv_nsec: ns.rem_euclid(1_000_000_000) as _ };
    Timestamps { last_access: ts(n.atime), last_modification: ts(n.mtime) }
}

fn open_dir(at: BorrowedFd, name: &str) -> Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match openat(at, name, flags, Mode::empty()) {
        Err(Errno::NOTDIR | Errno::LOOP) => bail!("im Ziel liegt dort eine Datei oder Verknüpfung"),
        r => Ok(r?),
    }
}

fn make_dir(at: BorrowedFd, name: &str, mode: u32) -> Result<()> {
    match mkdirat(at, name, Mode::from_raw_mode(mode)) {
        Ok(()) | Err(Errno::EXIST) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn current_times(fd: &OwnedFd) -> Result<Timestamps> {
    let s = rustix::fs::fstat(fd)?;
    Ok(Timestamps {
        last_access: Timespec { tv_sec: s.st_atime, tv_nsec: s.st_atime_nsec as _ },
        last_modification: Timespec { tv_sec: s.st_mtime, tv_nsec: s.st_mtime_nsec as _ },
    })
}

fn remove(at: BorrowedFd, name: &str) -> Result<()> {
    match unlinkat(at, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

impl Target {
    pub fn new(root: &Path, rights: Rights, existing: Existing) -> Result<Self> {
        fs::create_dir_all(root).with_context(|| format!("Zielordner {}", root.display()))?;
        let fd = rustix::fs::open(root, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        Ok(Self { stack: vec![Dir { rel: String::new(), fd, times: None }], rights, existing, late: false })
    }

    fn full(&self) -> bool {
        self.rights == Rights::Full
    }

    /// Geht in den Ordner `parent`. Fertige Ordner bekommen dabei ihre
    /// Zeiten, fehlende entstehen neu: Bei einer Auswahl nennt der Baum die
    /// Ordner darüber nicht.
    fn enter(&mut self, parent: &str) -> Result<()> {
        while self.stack.len() > 1 && self.stack.last().is_some_and(|d| d.rel != parent && !below(parent, &d.rel)) {
            self.pop();
        }
        loop {
            let top = self.stack.last().context("Baum ist schon fertig")?;
            if top.rel == parent {
                return Ok(());
            }
            let rest = if top.rel.is_empty() { parent } else { &parent[top.rel.len() + 1..] };
            let name = rest.split('/').next().unwrap_or(rest);
            ensure!(plain(name), "unzulässiger Pfad im Backup, übersprungen");
            make_dir(top.fd.as_fd(), name, 0o755)?;
            let fd = open_dir(top.fd.as_fd(), name)?;
            let times = self.late.then(|| current_times(&fd)).transpose()?;
            let rel = if top.rel.is_empty() { name.into() } else { format!("{}/{name}", top.rel) };
            self.stack.push(Dir { rel, fd, times });
        }
    }

    fn pop(&mut self) {
        if let Some(Dir { fd, times: Some(t), .. }) = self.stack.pop() {
            let _ = futimens(&fd, &t);
        }
    }

    fn mode(&self, n: &Node) -> Mode {
        Mode::from_raw_mode(n.mode & if self.full() { 0o7777 } else { 0o1777 })
    }

    fn xattrs<'n>(&self, n: &'n Node) -> impl Iterator<Item = (&'n str, &'n [u8])> {
        let full = self.full();
        n.xattrs.iter().filter(move |(k, _)| full || !k.starts_with("security.")).map(|(k, v)| (k.as_str(), &v.0[..]))
    }

    /// Besitzer, Rechte und erweiterte Attribute über den offenen Griff.
    fn meta(&self, fd: impl AsFd, n: &Node) {
        if self.rights == Rights::Plain {
            return;
        }
        let fd = fd.as_fd();
        let _ = fchown(fd, Some(Uid::from_raw(n.uid)), Some(Gid::from_raw(n.gid)));
        let _ = fchmod(fd, self.mode(n)); // nach fchown, das SUID löscht
        for (k, v) in self.xattrs(n) {
            let _ = fsetxattr(fd, k, v, XattrFlags::empty());
        }
    }

    /// Das Gleiche für Verknüpfungen, Pipes und Geräte, die man nicht öffnet.
    fn meta_at(&self, at: BorrowedFd, name: &str, n: &Node) {
        let _ = chownat(at, name, Some(Uid::from_raw(n.uid)), Some(Gid::from_raw(n.gid)), AtFlags::SYMLINK_NOFOLLOW);
        for (k, v) in self.xattrs(n) {
            let _ = lsetxattr(format!("/proc/self/fd/{}/{name}", at.as_raw_fd()), k, v, XattrFlags::empty());
        }
        let _ = utimensat(at, name, &times(n), AtFlags::SYMLINK_NOFOLLOW);
    }
}

impl Sink for Target {
    fn late(&mut self) {
        self.late = true;
    }

    fn finish(&mut self) {
        while !self.stack.is_empty() {
            self.pop();
        }
    }

    fn write(&mut self, n: &Node, content: &mut dyn FnMut(&mut dyn Content) -> Result<()>) -> Result<()> {
        if n.path.is_empty() {
            let root = self.stack.first_mut().context("Baum ist schon fertig")?;
            if self.rights == Rights::Full && n.kind == Kind::Dir {
                root.times = Some(times(n));
                self.meta(&self.stack[0].fd, n);
            }
            return Ok(());
        }
        let (parent, name) = n.split();
        ensure!(plain(name) && !n.path.starts_with('/'), "unzulässiger Pfad im Backup, übersprungen");
        ensure!(self.rights != Rights::Plain || matches!(n.kind, Kind::Dir | Kind::File), "wird hier nicht unterstützt");
        self.enter(parent)?;
        let at = self.stack.last().context("Baum ist schon fertig")?.fd.as_fd();
        match n.kind {
            Kind::Dir => {
                make_dir(at, name, if self.rights == Rights::Plain { 0o755 } else { 0o700 })?;
                let fd = open_dir(at, name)?;
                self.meta(&fd, n);
                self.stack.push(Dir { rel: n.path.clone(), fd, times: Some(times(n)) });
            }
            Kind::File => {
                let there = self.existing != Existing::Replace && statat(at, name, AtFlags::SYMLINK_NOFOLLOW).is_ok();
                let other = match self.existing {
                    Existing::Keep if there => return Ok(()),
                    Existing::Rename if there => other_name(name),
                    _ => name.to_owned(),
                };
                let name = &*other;
                // erst vollständig schreiben, dann an die richtige Stelle
                let tmp = ".bastion-tmp"; // `name` kann schon so lang sein wie erlaubt
                remove(at, tmp)?;
                let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                let f = File::from(openat(at, tmp, flags, Mode::RUSR | Mode::WUSR)?);
                let mut out = Out { f, sparse: n.sparse || self.rights == Rights::Plain };
                let r = content(&mut out).and_then(|()| {
                    let f = out.finish()?;
                    self.meta(&f, n);
                    let _ = futimens(&f, &times(n));
                    Ok(renameat(at, tmp, at, name)?)
                });
                if r.is_err() {
                    let _ = remove(at, tmp);
                }
                r?;
            }
            Kind::Symlink => {
                remove(at, name)?;
                symlinkat(&n.link, at, name)?;
                self.meta_at(at, name, n);
            }
            Kind::Hardlink => {
                let (mut parts, mut from) = (n.link.split('/').peekable(), self.stack[0].fd.try_clone()?);
                while let Some(part) = parts.next() {
                    ensure!(plain(part), "unzulässiger Pfad im Backup, übersprungen");
                    if parts.peek().is_some() {
                        from = open_dir(from.as_fd(), part)?;
                    } else {
                        remove(at, name)?;
                        linkat(&from, part, at, name, AtFlags::empty()).with_context(|| format!("Hardlink auf {}", n.link))?;
                    }
                }
            }
            Kind::Char | Kind::Block | Kind::Fifo => {
                ensure!(self.full() || n.kind == Kind::Fifo, "Gerätedatei, in einem anderen Zielordner nicht wiederhergestellt");
                let t = match n.kind {
                    Kind::Char => FileType::CharacterDevice,
                    Kind::Block => FileType::BlockDevice,
                    _ => FileType::Fifo,
                };
                remove(at, name)?;
                mknodat(at, name, t, self.mode(n), n.rdev)?;
                self.meta_at(at, name, n);
            }
            Kind::Socket => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn node(path: &str, kind: Kind, link: &str) -> Node {
        Node { path: path.into(), kind, link: link.into(), mode: 0o4755, ..Node::default() }
    }

    /// Gefälschte Pfade dürfen nichts außerhalb des Ziels anlegen.
    #[test]
    fn stays_inside() {
        let base = std::env::temp_dir().join(format!("bastion-rs-{}", std::process::id()));
        let (out, root) = (base.join("aussen"), base.join("ziel"));
        fs::create_dir_all(&out).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(out.join("geheim"), "alt").unwrap();
        symlink(&out, root.join("schon-da")).unwrap();
        let mut t = Target::new(&root, Rights::Restricted, Existing::Replace).unwrap();
        let mut put = |n: Node| t.write(&n, &mut |f| f.write_all(b"neu"));

        put(node("", Kind::Dir, "")).unwrap();
        put(node("raus", Kind::Symlink, out.to_str().unwrap())).unwrap();
        for bad in ["../x", "/x", "raus/geheim", "schon-da/geheim", "a/../../x", "./x", "..", ".", "a//b", "x\0y", "neu/../x"] {
            assert!(put(node(bad, Kind::File, "")).is_err(), "{bad}");
        }
        assert!(put(node("schon-da", Kind::Dir, "")).is_err());
        for link in ["../aussen/geheim", "raus/geheim", "/etc/passwd", "", ".."] {
            assert!(put(node("hart", Kind::Hardlink, link)).is_err(), "{link}");
        }
        assert!(put(node("geraet", Kind::Char, "")).is_err());
        // eine Datei über einer Verknüpfung ersetzt die Verknüpfung selbst
        put(node("raus", Kind::File, "")).unwrap();
        put(node("d", Kind::Dir, "")).unwrap();
        put(node("d/e", Kind::File, "")).unwrap();
        // bei einer Auswahl fehlen die Ordner darüber im Baum
        put(node("tief/unten/f", Kind::File, "")).unwrap();
        put(node(&"x".repeat(255), Kind::File, "")).unwrap();
        t.finish();

        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::read(out.join("geheim")).unwrap(), b"alt");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&base).unwrap().count(), 2);
        assert_eq!(fs::symlink_metadata(root.join("raus")).unwrap().mode() & 0o7777, 0o755, "ohne SUID");
        assert!(root.join("d/e").is_file() && root.join("tief/unten/f").is_file());
        fs::remove_dir_all(&base).unwrap();
    }
}
