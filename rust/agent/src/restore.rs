//! Stellt Ordner aus einer Exportdatei wieder her.
//!
//! Der Baum nennt Ordner immer vor ihrem Inhalt. Deshalb genügt ein Stapel
//! der gerade offenen Ordner: Jeder Name wird nur in dem Ordner angelegt,
//! der dort offen ist. Ein gefälschter Pfad (`../`, Verknüpfungen) kann
//! nicht aus dem Ziel herausführen.

use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::bundle::Reader;
use bastion_core::model::{Id, Kind, Node, Volume};
use crossbeam_channel::{Receiver, Sender, bounded};
use rustix::fs::{
    AtFlags, FileType, Gid, Mode, OFlags, Timespec, Timestamps, Uid, XattrFlags, chownat, fchmod, fchown, fsetxattr, futimens, linkat,
    lsetxattr, mkdirat, mknodat, openat, renameat, symlinkat, unlinkat, utimensat,
};
use rustix::io::Errno;
use std::fs::{self, File};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::thread;

const FETCHERS: usize = 8;
const AHEAD: usize = 48;

struct Dir {
    rel: String,
    fd: OwnedFd,
    times: Option<Timestamps>,
}

pub struct Target {
    stack: Vec<Dir>,
    /// Auch Rechte übernehmen, die auf einem fremden Rechner gefährlich
    /// wären: SUID, Geräte, Capabilities und den Besitzer des Zielordners.
    full: bool,
}

fn times(n: &Node) -> Timestamps {
    let ts = |ns: i64| Timespec { tv_sec: ns.div_euclid(1_000_000_000), tv_nsec: ns.rem_euclid(1_000_000_000) as _ };
    Timestamps { last_access: ts(n.atime), last_modification: ts(n.mtime) }
}

fn plain(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\0'])
}

fn open_dir(at: BorrowedFd, name: &str) -> Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match openat(at, name, flags, Mode::empty()) {
        Err(Errno::NOTDIR | Errno::LOOP) => bail!("im Ziel liegt dort eine Datei oder Verknüpfung"),
        r => Ok(r?),
    }
}

fn remove(at: BorrowedFd, name: &str) -> Result<()> {
    match unlinkat(at, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

impl Target {
    pub fn new(root: &Path, full: bool) -> Result<Self> {
        fs::create_dir_all(root).with_context(|| format!("Zielordner {}", root.display()))?;
        let fd = rustix::fs::open(root, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        Ok(Self { stack: vec![Dir { rel: String::new(), fd, times: None }], full })
    }

    /// Schließt fertige Ordner und setzt dabei ihre Zeiten.
    fn leave(&mut self, parent: &str) {
        while self.stack.len() > 1 && self.stack.last().is_some_and(|d| d.rel != parent && !below(parent, &d.rel)) {
            self.pop();
        }
    }

    fn pop(&mut self) {
        if let Some(Dir { fd, times: Some(t), .. }) = self.stack.pop() {
            let _ = futimens(&fd, &t);
        }
    }

    pub fn finish(&mut self) {
        while !self.stack.is_empty() {
            self.pop();
        }
    }

    fn mode(&self, n: &Node) -> Mode {
        Mode::from_raw_mode(n.mode & if self.full { 0o7777 } else { 0o1777 })
    }

    fn xattrs<'n>(&self, n: &'n Node) -> impl Iterator<Item = (&'n str, &'n [u8])> {
        let full = self.full;
        n.xattrs.iter().filter(move |(k, _)| full || !k.starts_with("security.")).map(|(k, v)| (k.as_str(), &v.0[..]))
    }

    /// Besitzer, Rechte und erweiterte Attribute über den offenen Griff.
    fn meta(&self, fd: impl AsFd, n: &Node) {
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

    pub fn write(&mut self, n: &Node, content: &mut dyn FnMut(&mut File) -> Result<()>) -> Result<()> {
        if n.path.is_empty() {
            let root = self.stack.first_mut().context("Baum ist schon fertig")?;
            if self.full && n.kind == Kind::Dir {
                root.times = Some(times(n));
                self.meta(&self.stack[0].fd, n);
            }
            return Ok(());
        }
        let (parent, name) = n.split();
        ensure!(plain(name) && !n.path.starts_with('/'), "unzulässiger Pfad im Backup, übersprungen");
        self.leave(parent);
        let dir = self.stack.last().filter(|d| d.rel == parent).context("Ordner darüber fehlt, übersprungen")?;
        let at = dir.fd.as_fd();
        match n.kind {
            Kind::Dir => {
                match mkdirat(at, name, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                let fd = open_dir(at, name)?;
                self.meta(&fd, n);
                self.stack.push(Dir { rel: n.path.clone(), fd, times: Some(times(n)) });
            }
            Kind::File => {
                // erst vollständig schreiben, dann an die richtige Stelle
                let tmp = format!("{name}.bastion-tmp");
                remove(at, &tmp)?;
                let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                let mut f = File::from(openat(at, &tmp, flags, Mode::RUSR | Mode::WUSR)?);
                let r = content(&mut f).and_then(|()| {
                    self.meta(&f, n);
                    let _ = futimens(&f, &times(n));
                    Ok(renameat(at, &tmp, at, name)?)
                });
                if r.is_err() {
                    let _ = remove(at, &tmp);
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
                ensure!(self.full || n.kind == Kind::Fifo, "Gerätedatei, in einem anderen Zielordner nicht wiederhergestellt");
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

fn below(p: &str, dir: &str) -> bool {
    p.strip_prefix(dir).is_some_and(|r| dir.is_empty() || r.starts_with('/'))
}

enum Msg {
    Node(Node),
    Block(Receiver<Result<Vec<u8>>>),
}

/// Holt Blöcke im Voraus und schreibt in der Reihenfolge des Baums.
/// Liefert Dateien, Bytes und Fehler.
fn volume(r: &Reader, v: &Volume, t: &mut Target) -> Result<(u64, u64, u64)> {
    let (mut files, mut bytes, mut errors) = (0, 0, 0);
    let (order, ordered) = bounded::<Msg>(256);
    let (work, todo) = bounded::<(Id, Sender<Result<Vec<u8>>>)>(AHEAD);
    let (acquire, release) = bounded::<()>(AHEAD); // Blöcke im Speicher
    thread::scope(|s| {
        for _ in 0..FETCHERS {
            let todo = todo.clone();
            s.spawn(move || todo.iter().for_each(|(id, to)| _ = to.send(r.get(&id))));
        }
        drop(todo);
        let read = s.spawn(move || {
            r.tree(&v.tree, |mut n| {
                let ids = std::mem::take(&mut n.chunks);
                n.stream_size = ids.len() as i64; // so viele Blöcke folgen
                order.send(Msg::Node(n)).ok().context("abgebrochen")?;
                for id in ids {
                    let (tx, rx) = bounded(1);
                    acquire.send(()).ok().context("abgebrochen")?;
                    work.send((id, tx)).ok().context("abgebrochen")?;
                    order.send(Msg::Block(rx)).ok().context("abgebrochen")?;
                }
                Ok(())
            })
        });
        while let Ok(m) = ordered.recv() {
            let Msg::Node(n) = m else { continue }; // Rest einer Datei mit Fehler
            let mut left = n.stream_size;
            let mut next = || -> Result<Option<Vec<u8>>> {
                if left == 0 {
                    return Ok(None);
                }
                left -= 1;
                let Msg::Block(b) = ordered.recv()? else { return Err(anyhow!("Reihenfolge")) };
                let b = b.recv()?;
                release.recv()?;
                b.map(Some)
            };
            let res = t.write(&n, &mut |f| {
                if let Some(b) = &n.inline {
                    f.write_all(&b.0)?;
                }
                while let Some(b) = next()? {
                    f.write_all(&b)?;
                }
                Ok(())
            });
            while !matches!(next(), Ok(None)) {}
            if let Err(e) = res {
                errors += 1;
                eprintln!("Fehler: {}: {e:#}", n.path);
            }
            if n.kind == Kind::File {
                files += 1;
                bytes += n.size as u64;
            }
        }
        read.join().expect("Baum lesen abgestürzt")
    })?;
    t.finish();
    Ok((files, bytes, errors))
}

pub fn run(file: &str, to: &Path, full: bool, pass: &str) -> Result<()> {
    rustix::process::umask(Mode::empty());
    let r = Reader::open(file, pass)?;
    let mut bad = 0;
    for (i, v) in r.snapshot.volumes.iter().enumerate() {
        ensure!(r.snapshot.os == "linux" && !v.win_stream, "Die Sicherung stammt von einem anderen Betriebssystem");
        let to = if r.snapshot.volumes.len() == 1 { to.to_owned() } else { to.join((i + 1).to_string()) };
        let (files, bytes, errors) = volume(&r, v, &mut Target::new(&to, full)?)?;
        println!("{} nach {}: {files} Dateien, {} MiB, {errors} Fehler", v.key, to.display(), bytes >> 20);
        bad += errors;
    }
    ensure!(bad == 0, "{bad} Einträge nicht wiederhergestellt");
    Ok(())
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
        let mut t = Target::new(&root, false).unwrap();
        let mut put = |n: Node| t.write(&n, &mut |f| Ok(f.write_all(b"neu")?));

        put(node("", Kind::Dir, "")).unwrap();
        put(node("raus", Kind::Symlink, out.to_str().unwrap())).unwrap();
        for bad in ["../x", "/x", "raus/geheim", "schon-da/geheim", "a/../../x", "./x", "..", ".", "a//b", "x\0y", "fehlt/x"] {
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
        t.finish();

        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::read(out.join("geheim")).unwrap(), b"alt");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&base).unwrap().count(), 2);
        assert_eq!(fs::symlink_metadata(root.join("raus")).unwrap().mode() & 0o7777, 0o755, "ohne SUID");
        assert!(root.join("d/e").is_file());
        fs::remove_dir_all(&base).unwrap();
    }
}
