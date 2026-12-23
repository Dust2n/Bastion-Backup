//! Stellt Ordner wieder her.
//!
//! Der Baum nennt Ordner immer vor ihrem Inhalt. Deshalb genügt ein Stapel
//! der gerade offenen Ordner: Jeder Name wird nur in dem Ordner angelegt,
//! der dort offen ist. Ein gefälschter Pfad (`../`, Verknüpfungen) kann
//! nicht aus dem Ziel herausführen.

use crate::upload::{Cancel, lock};
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::model::{ChunkReader, Id, Kind, Node, Volume, read_tree};
use crossbeam_channel::{Receiver, Sender, bounded};
use rustix::fs::{
    AtFlags, FileType, Gid, Mode, OFlags, Timespec, Timestamps, Uid, XattrFlags, chownat, fchmod, fchown, fsetxattr, futimens, linkat,
    lsetxattr, mkdirat, mknodat, openat, renameat, statat, symlinkat, unlinkat, utimensat,
};
use rustix::io::Errno;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::sync::Mutex;
use std::thread;

const FETCHERS: usize = 8;
const AHEAD: usize = 48;

struct Dir {
    rel: String,
    fd: OwnedFd,
    times: Option<Timestamps>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Rights {
    /// Alles übernehmen: Das System kommt an seinen Platz zurück.
    Full,
    /// Ohne das, was auf einem fremden Rechner gefährlich wäre: SUID,
    /// Geräte, Capabilities und der Besitzer des Zielordners.
    Restricted,
    /// Nur Inhalt und Zeiten, zum Beispiel bei Platten einer VM.
    Plain,
}

/// Was mit Dateien geschieht, die es im Ziel schon gibt.
#[derive(Clone, Copy, PartialEq, Default)]
pub enum Existing {
    #[default]
    Replace,
    Keep,
    /// Die Datei aus der Sicherung bekommt einen anderen Namen.
    Rename,
}

impl From<&str> for Existing {
    fn from(s: &str) -> Self {
        match s {
            "never" => Self::Keep,
            "rename" => Self::Rename,
            _ => Self::Replace,
        }
    }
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

/// `bild.jpg` wird zu `bild.restored-20261223-101500.jpg`.
fn other_name(name: &str) -> String {
    let (base, ext) = name.split_at(name.rfind('.').unwrap_or(name.len()));
    format!("{base}.restored-{}{ext}", jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S"))
}

/// Nimmt den Inhalt einer Datei der Reihe nach an.
pub trait Content {
    fn write_all(&mut self, b: &[u8]) -> Result<()>;
}

/// Wohin ein Volume geschrieben wird: ein Ordner oder die Platten einer VM.
pub trait Sink {
    /// `content` schreibt den Inhalt von `n`.
    fn write(&mut self, n: &Node, content: &mut dyn FnMut(&mut dyn Content) -> Result<()>) -> Result<()>;
    /// Ab jetzt kommen Nachzügler, für die der Baum schon vorbei ist.
    fn late(&mut self) {}
    fn finish(&mut self) {}
}

/// Datei im Ziel. Bei Platten einer VM bleiben Nullen als Löcher frei.
struct Out {
    f: File,
    sparse: bool,
}

impl Content for Out {
    fn write_all(&mut self, b: &[u8]) -> Result<()> {
        if !self.sparse {
            return Ok(self.f.write_all(b)?);
        }
        for part in b.chunks(64 << 10) {
            if part.iter().all(|x| *x == 0) {
                self.f.seek(SeekFrom::Current(part.len() as i64))?;
            } else {
                self.f.write_all(part)?;
            }
        }
        Ok(())
    }
}

impl Out {
    fn finish(mut self) -> Result<File> {
        if self.sparse {
            let end = self.f.stream_position()?;
            self.f.set_len(end)?;
        }
        Ok(self.f)
    }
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
                let tmp = format!("{name}.bastion-tmp");
                remove(at, &tmp)?;
                let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                let f = File::from(openat(at, &tmp, flags, Mode::RUSR | Mode::WUSR)?);
                let mut out = Out { f, sparse: self.rights == Rights::Plain };
                let r = content(&mut out).and_then(|()| {
                    let f = out.finish()?;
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

fn below(p: &str, dir: &str) -> bool {
    p.strip_prefix(dir).is_some_and(|r| dir.is_empty() || r.starts_with('/'))
}

enum Msg {
    Node(Node),
    Block(Receiver<Result<Vec<u8>>>),
}

/// Liegt `path` in der Auswahl? Eine leere Auswahl meint alles.
fn selected(path: &str, sel: &[String]) -> bool {
    sel.is_empty() || sel.iter().map(|s| s.trim_matches('/')).any(|s| s.is_empty() || path == s || below(path, s))
}

#[derive(Default)]
pub struct Stats {
    pub files: i64,
    pub bytes: i64,
    pub errors: u64,
    /// Die ersten Fehler im Wortlaut.
    pub named: Vec<String>,
}

impl Stats {
    fn fail(&mut self, path: &str, e: &anyhow::Error) {
        self.errors += 1;
        if self.named.len() < 500 {
            self.named.push(format!("{path}: {e:#}"));
        }
    }
}

/// Liefert den Inhalt eines Blocks.
pub type Get<'a> = &'a (dyn Fn(&Id) -> Result<Vec<u8>> + Sync);

/// Hardlinks der Auswahl, deren erste Datei nicht dazugehört. Sie werden zu
/// eigenen Dateien.
fn outside(get: Get, v: &Volume, sel: &[String]) -> Result<HashMap<String, Option<Node>>> {
    let mut out = HashMap::new();
    if !sel.is_empty() {
        read_tree(ChunkReader::new(&v.tree, get), |n| {
            if n.kind == Kind::Hardlink && selected(&n.path, sel) && !selected(&n.link, sel) {
                out.insert(n.link, None);
            }
            Ok(())
        })?;
    }
    Ok(out)
}

/// Liest eine kleine Datei aus einem Volume.
pub fn small_file(get: Get, v: &Volume, path: &str) -> Result<Vec<u8>> {
    let mut found = None;
    read_tree(ChunkReader::new(&v.tree, get), |n| {
        if n.path == path {
            ensure!(n.stream_size <= 16 << 20, "{path} ist zu groß");
            let mut b = n.inline.map(|b| b.0).unwrap_or_default();
            for id in &n.chunks {
                b.extend(get(id)?);
            }
            found = Some(b);
        }
        Ok(())
    })?;
    found.with_context(|| format!("{path} fehlt im Backup"))
}

/// Schreibt die Auswahl eines Volumes. Holt Blöcke im Voraus und schreibt in
/// der Reihenfolge des Baums.
pub fn volume(get: Get, v: &Volume, t: &mut dyn Sink, sel: &[String], cancel: &Cancel, progress: &mut dyn FnMut(&Stats)) -> Result<Stats> {
    let originals = Mutex::new(outside(get, v, sel).context("Verzeichnisbaum lesen")?);
    let (mut st, mut copies) = (Stats::default(), vec![]);
    let (order, ordered) = bounded::<Msg>(256);
    let (work, todo) = bounded::<(Id, Sender<Result<Vec<u8>>>)>(AHEAD);
    let (acquire, release) = bounded::<()>(AHEAD); // Blöcke im Speicher
    thread::scope(|s| -> Result<()> {
        let (ordered, release) = (ordered, release); // enden mit dieser Schleife
        for _ in 0..FETCHERS {
            let todo = todo.clone();
            s.spawn(move || todo.iter().for_each(|(id, to)| _ = to.send(get(&id))));
        }
        drop(todo);
        let originals = &originals;
        let read = s.spawn(move || {
            read_tree(ChunkReader::new(&v.tree, get), |mut n| {
                if let Some(o) = lock(originals).get_mut(&n.path) {
                    *o = Some(n.clone());
                }
                if !selected(&n.path, sel) {
                    return Ok(());
                }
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
            cancel.check()?;
            let Msg::Node(n) = m else { continue }; // Rest einer Datei mit Fehler
            if n.kind == Kind::Hardlink && lock(originals).contains_key(&n.link) {
                copies.push(n);
                continue;
            }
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
                    cancel.check()?;
                    f.write_all(&b)?;
                }
                Ok(())
            });
            while !cancel.is_set() && !matches!(next(), Ok(None)) {}
            cancel.check()?;
            if let Err(e) = res {
                st.fail(&n.path, &e);
            }
            if n.kind == Kind::File {
                st.files += 1;
                st.bytes += n.size;
            }
            if st.files % 200 == 0 || n.size > 64 << 20 {
                progress(&st);
            }
        }
        read.join().expect("Baum lesen abgestürzt").context("Verzeichnisbaum lesen")
    })?;

    let originals = originals.into_inner().unwrap_or_default();
    t.late();
    for link in copies {
        cancel.check()?;
        let Some(Some(o)) = originals.get(&link.link) else {
            st.fail(&link.path, &anyhow!("Ziel des Hardlinks {} fehlt", link.link));
            continue;
        };
        let n = Node { path: link.path, ..o.clone() };
        let r = t.write(&n, &mut |f| {
            if let Some(b) = &n.inline {
                f.write_all(&b.0)?;
            }
            n.chunks.iter().try_for_each(|id| f.write_all(&get(id)?))
        });
        match r {
            Ok(()) => (st.files, st.bytes) = (st.files + 1, st.bytes + n.size),
            Err(e) => st.fail(&n.path, &e),
        }
    }
    t.finish();
    progress(&st);
    Ok(st)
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
        t.finish();

        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::read(out.join("geheim")).unwrap(), b"alt");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&base).unwrap().count(), 2);
        assert_eq!(fs::symlink_metadata(root.join("raus")).unwrap().mode() & 0o7777, 0o755, "ohne SUID");
        assert!(root.join("d/e").is_file() && root.join("tief/unten/f").is_file());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn selection() {
        let sel = ["a/b".to_owned(), "/c/".to_owned()];
        assert!(["a/b", "a/b/x", "c", "c/d"].iter().all(|p| selected(p, &sel)));
        assert!(["", "a", "a/bc", "cd"].iter().all(|p| !selected(p, &sel)));
        assert!(selected("x", &[]));
        assert!(other_name("a.b.txt").starts_with("a.b.restored-") && other_name("a.b.txt").ends_with(".txt"));
        assert!(other_name("ohne").starts_with("ohne.restored-"));
    }

    /// Nullen bleiben als Löcher frei, der Inhalt ist trotzdem gleich.
    #[test]
    fn holes() {
        let p = std::env::temp_dir().join(format!("bastion-loch-{}", std::process::id()));
        let mut want = vec![0; 3 << 20];
        want[1 << 20] = 7;
        let mut o = Out { f: File::create(&p).unwrap(), sparse: true };
        want.chunks(700_001).for_each(|c| o.write_all(c).unwrap());
        o.finish().unwrap();
        assert!(fs::read(&p).unwrap() == want);
        fs::remove_file(&p).unwrap();
    }
}
