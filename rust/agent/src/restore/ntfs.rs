//! Schreibt ein Volume von Windows unter Linux. Die Dateien kommen als Strom
//! von `BackupRead`, Rechte und alles Weitere nimmt `ntfs-3g` als erweiterte
//! Attribute an.
//!
//! Nur für frisch formatierte Platten im Rettungssystem: Dort gibt es nichts,
//! das zu ersetzen oder zu erhalten wäre. Meist schreibt [`fresh`] ohne
//! `ntfs-3g`, dieser Weg bleibt für Laufwerke, die es nicht kann.

pub mod fresh;

use super::{Content, Failed, Sink, below, plain};
use crate::upload::lock;
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::model::{Kind, Node};
use crossbeam_channel::{Sender, bounded};
use rustix::fs::{XattrFlags, lsetxattr};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

const DATA: u32 = 1;
const EXTRA: u32 = 2;
const RIGHTS: u32 = 3;
const NAMED: u32 = 4;
const OBJECT: u32 = 7;
const REPARSE: u32 = 8;
const SPARSE_BLOCK: u32 = 9;
/// Steht nie im Strom: Inhalt, der bis zuletzt wartet.
const SMALL: u32 = u32::MAX;
/// Schreibgeschützt, versteckt, System, Archiv, temporär, offline, nicht indiziert.
const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000;
/// Das hat jede neue Datei schon.
const ARCHIVE: u32 = 0x20;
/// Sekunden von 1601 bis 1970 in Schritten zu 100 ns.
const EPOCH: i64 = 116_444_736_000_000_000;

/// Jede Datei kostet rund acht Wege zu `ntfs-3g` und zurück. So viele Dateien
/// sind gleichzeitig unterwegs, damit es darauf nicht warten muss.
const WRITERS: usize = 8;
/// Größere Dateien schreibt der Aufrufer selbst.
const LIGHT: i64 = 1 << 20;

pub struct Ntfs {
    disk: Arc<Disk>,
    /// Ordner, deren Zeiten noch zu setzen sind. Erst am Ende, jede neue Datei
    /// darin ändert sie.
    dirs: Vec<Node>,
    /// Ordner, die Verknüpfungen sind. Dahinter kommt nichts.
    links: Vec<String>,
    work: Option<Sender<Work>>,
    writers: Vec<JoinHandle<()>>,
    left: Arc<Left>,
}

/// Das Volume, auf das alle schreiben.
struct Disk {
    root: PathBuf,
    /// Auf FAT und exFAT gibt es nur Inhalt und Zeiten.
    ntfs: bool,
}

/// Ein Eintrag mit seinem ganzen Inhalt.
struct Work(Node, Vec<u8>);

/// Was noch geschrieben wird und was dabei schiefging.
#[derive(Default)]
struct Left {
    state: Mutex<(HashSet<String>, Vec<Failed>)>,
    done: Condvar,
}

impl Left {
    fn wait(&self, busy: impl Fn(&HashSet<String>) -> bool) {
        let mut st = lock(&self.state);
        while busy(&st.0) {
            st = self.done.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Sammelt den Inhalt eines Eintrags.
impl Content for Vec<u8> {
    fn write_all(&mut self, b: &[u8]) -> Result<()> {
        self.extend_from_slice(b);
        Ok(())
    }
}

/// Wird der Eintrag eine Verknüpfung? Ein beschädigter Strom zählt mit, ihn
/// meldet das Schreiben.
fn is_link(mut b: &[u8]) -> bool {
    while let Some((h, rest)) = b.split_first_chunk::<20>() {
        let int = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let size = u64::from(int(8)) | (u64::from(int(12)) << 32);
        let next = size.checked_add(int(16).into()).and_then(|n| usize::try_from(n).ok()).and_then(|n| rest.get(n..));
        match next {
            Some(n) if int(0) != REPARSE => b = n,
            _ => return true,
        }
    }
    !b.is_empty()
}

fn times(n: &Node) -> Vec<u8> {
    let one = |ns: i64| if ns == 0 { 0 } else { ns.div_euclid(100) + EPOCH };
    [n.btime, n.mtime, n.atime, n.ctime].map(one).iter().flat_map(|t| t.to_le_bytes()).collect()
}

/// Was zu einer Datei außer dem Inhalt gehört.
#[derive(Default)]
struct Extras {
    rights: Vec<u8>,
    extra: Vec<u8>,
    object: Vec<u8>,
    reparse: Vec<u8>,
}

enum State {
    Head,
    Name {
        id: u32,
        size: u64,
        len: usize,
    },
    Body {
        id: u32,
        left: u64,
    },
    /// Vor den Daten steht, wohin sie gehören.
    Offset {
        left: u64,
    },
}

/// Nimmt die Teile einer Datei entgegen.
trait Parts {
    /// Liefert die Kennung, unter der der Inhalt danach kommt.
    fn begin(&mut self, id: u32, name: &[u8], size: u64) -> Result<u32>;
    /// Der Inhalt geht an einer späteren Stelle weiter.
    fn seek(&mut self, at: u64) -> Result<()>;
    fn body(&mut self, id: u32, b: &[u8]) -> Result<()>;
}

/// Zerlegt den Strom, der in beliebigen Stücken kommt.
struct Parser<T> {
    to: T,
    state: State,
    held: Vec<u8>,
}

/// Schreibt die Teile in ein eingehängtes Volume.
struct Mounted<'a> {
    path: &'a Path,
    ntfs: bool,
    file: Option<File>,
    named: Option<File>,
    extras: Extras,
    /// Kleiner Inhalt und kleine Datenströme (mit Pfad). Sie kommen zuletzt:
    /// Sonst liegen sie schon im Dateieintrag, und für die Zusatzattribute
    /// müsste ntfs-3g den Namen auslagern. Windows hält das für beschädigt.
    small: Vec<(Option<PathBuf>, Vec<u8>)>,
}

/// So groß ist ein Dateieintrag. Größerer Inhalt liegt immer daneben.
const RECORD: u64 = 1024;

/// Name eines Datenstroms, er steht als `:name:$DATA` da.
fn stream_name(b: &[u8]) -> Result<String> {
    let units: Vec<_> = b.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    let name = String::from_utf16(&units).context("Name eines Datenstroms")?;
    let name = name.trim_start_matches(':').split(':').next().unwrap_or_default();
    ensure!(plain(name), "unzulässiger Name eines Datenstroms");
    Ok(name.into())
}

impl Extras {
    fn add(&mut self, id: u32, b: &[u8]) {
        match id {
            RIGHTS => self.rights.extend(b),
            EXTRA => self.extra.extend(b),
            OBJECT => self.object.extend(b),
            REPARSE => self.reparse.extend(b),
            _ => {}
        }
    }
}

impl Parts for Mounted<'_> {
    fn begin(&mut self, id: u32, name: &[u8], size: u64) -> Result<u32> {
        self.named = None;
        if id == NAMED && self.ntfs {
            let mut p = self.path.as_os_str().to_owned();
            p.push(format!(":{}", stream_name(name)?));
            if size < RECORD {
                self.small.push((Some(p.into()), vec![]));
            } else {
                self.named = Some(File::create(p).context("Datenstrom")?);
            }
        }
        if id == DATA && size < RECORD {
            self.small.push((None, vec![]));
        }
        Ok(if size < RECORD && (id == DATA || id == NAMED && self.ntfs) { SMALL } else { id })
    }

    fn seek(&mut self, at: u64) -> Result<()> {
        self.file.as_mut().context("Ordner mit Inhalt")?.seek(SeekFrom::Start(at))?;
        Ok(())
    }

    fn body(&mut self, id: u32, b: &[u8]) -> Result<()> {
        match id {
            DATA | SPARSE_BLOCK => self.file.as_mut().context("Ordner mit Inhalt")?.write_all(b)?,
            NAMED => self.named.iter_mut().try_for_each(|f| f.write_all(b))?,
            SMALL => self.small.last_mut().into_iter().for_each(|(_, s)| s.extend(b)),
            _ => self.extras.add(id, b),
        }
        Ok(())
    }
}

impl<T: Parts> Parser<T> {
    fn new(to: T) -> Self {
        Self { to, state: State::Head, held: vec![] }
    }

    /// Sammelt, bis `n` Bytes da sind.
    fn take(&mut self, b: &mut &[u8], n: usize) -> Option<Vec<u8>> {
        let part = (n - self.held.len()).min(b.len());
        self.held.extend(&b[..part]);
        *b = &b[part..];
        (self.held.len() == n).then(|| std::mem::take(&mut self.held))
    }

    fn begin(&mut self, id: u32, name: &[u8], size: u64) -> Result<()> {
        ensure!(![RIGHTS, EXTRA, OBJECT, REPARSE].contains(&id) || size <= 1 << 20, "Datenstrom beschädigt");
        let to = self.to.begin(id, name, size)?;
        self.state = match (id, size) {
            (SPARSE_BLOCK, 8..) => State::Offset { left: size - 8 },
            (_, 0) => State::Head,
            _ => State::Body { id: to, left: size },
        };
        Ok(())
    }

    fn complete(&self) -> Result<()> {
        ensure!(matches!(self.state, State::Head) && self.held.is_empty(), "Datei im Backup unvollständig");
        Ok(())
    }
}

impl<T: Parts> Content for Parser<T> {
    fn write_all(&mut self, mut b: &[u8]) -> Result<()> {
        while !b.is_empty() {
            match self.state {
                State::Head => {
                    let Some(h) = self.take(&mut b, 20) else { break };
                    let int = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
                    let (id, len) = (int(0), int(16) as usize);
                    let size = u64::from(int(8)) | (u64::from(int(12)) << 32);
                    ensure!(len <= 2048, "Datenstrom beschädigt");
                    if len == 0 {
                        self.begin(id, &[], size)?;
                    } else {
                        self.state = State::Name { id, size, len };
                    }
                }
                State::Name { id, size, len } => {
                    let Some(name) = self.take(&mut b, len) else { break };
                    self.begin(id, &name, size)?;
                }
                State::Offset { left } => {
                    let Some(o) = self.take(&mut b, 8) else { break };
                    let at = u64::from_le_bytes(o.try_into().unwrap_or_default());
                    self.to.seek(at)?;
                    self.state = if left == 0 { State::Head } else { State::Body { id: SPARSE_BLOCK, left } };
                }
                State::Body { id, left } => {
                    let n = left.min(b.len() as u64);
                    let (now, rest) = b.split_at(n as usize);
                    self.to.body(id, now)?;
                    b = rest;
                    self.state = if left == n { State::Head } else { State::Body { id, left: left - n } };
                }
            }
        }
        Ok(())
    }
}

/// Windows meldet die Zusatzattribute mit 0 hinter dem letzten. Auf der Platte
/// steht dort seine Länge, aufgefüllt auf 4 Bytes.
fn extra(b: &[u8]) -> Option<Vec<u8>> {
    let (mut out, mut rest) = (vec![], b);
    while !rest.is_empty() {
        let next = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let len = 9 + usize::from(*rest.get(5)?) + usize::from(u16::from_le_bytes([*rest.get(6)?, *rest.get(7)?]));
        let full = len.next_multiple_of(4);
        out.extend((full as u32).to_le_bytes());
        out.extend(rest.get(4..len)?);
        out.resize(out.len() + full - len, 0);
        rest = if next == 0 { &[] } else { rest.get(next.max(len)..)? };
    }
    Some(out)
}

fn set(p: &Path, name: &str, v: &[u8]) -> Result<()> {
    lsetxattr(p, format!("system.ntfs_{name}"), v, XattrFlags::empty()).with_context(|| format!("{name} nicht übernommen"))
}

/// Setzt den kurzen Namen. Wie unter Windows: Nicht jedes Volume führt welche.
fn short_name(p: &Path, n: &Node) {
    if needs_short(&n.path, &n.short) {
        let _ = set(p, "dos_name", n.short.as_bytes());
    }
}

/// Ist der Name selbst schon kurz, würde ntfs-3g nur dessen Art ändern. Liegt
/// er bei einer stark zerstückelten Datei nicht mehr im Haupteintrag,
/// speichert es das nur im Ordner, und Windows findet die Datei nicht mehr.
fn needs_short(path: &str, short: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    !name.is_empty() && !short.is_empty() && name.to_uppercase() != short.to_uppercase()
}

/// Schreibt, was beim Lesen zurückgestellt wurde, und setzt die Länge.
fn finish(mut file: Option<File>, small: Vec<(Option<PathBuf>, Vec<u8>)>, size: i64) -> Result<()> {
    for (stream, data) in small {
        match (stream, &mut file) {
            (Some(p), _) => fs::write(p, data).context("Datenstrom")?,
            (None, Some(f)) => {
                f.rewind()?;
                f.write_all(&data)?;
            }
            (None, None) => ensure!(data.is_empty(), "Ordner mit Inhalt"),
        }
    }
    // Endet sie mit einer Lücke, fehlt noch etwas. Sonst kostet es nur einen Weg
    if let Some(mut f) = file
        && let size = size.max(0) as u64
        && f.stream_position()? != size
    {
        f.set_len(size)?;
    }
    Ok(())
}

impl Disk {
    fn path(&self, rel: &str) -> PathBuf {
        if rel.is_empty() { self.root.clone() } else { self.root.join(rel) }
    }

    fn times(&self, p: &Path, n: &Node) {
        if self.ntfs {
            let _ = set(p, "times", &times(n));
        } else if let Ok(f) = File::open(p) {
            let at = |ns: i64| std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ns.max(0) as u64);
            let _ = f.set_times(fs::FileTimes::new().set_modified(at(n.mtime)).set_accessed(at(n.atime)));
        }
    }

    /// Schreibt einen Eintrag. Den Ordner, in den er gehört, gibt es schon.
    fn write(&self, n: &Node, content: Fill) -> Result<()> {
        let p = self.path(&n.path);
        match n.kind {
            Kind::Dir => self.fill(&p, n, None, content),
            Kind::File => {
                let f = OpenOptions::new().write(true).create_new(true).open(&p)?;
                let r = self.fill(&p, n, Some(f), content);
                self.times(&p, n);
                r
            }
            Kind::Hardlink => {
                fs::hard_link(self.path(&n.link), &p).with_context(|| format!("Hardlink auf {}", n.link))?;
                if self.ntfs {
                    short_name(&p, n);
                }
                Ok(())
            }
            _ => bail!("gibt es in Backups von Windows nicht"),
        }
    }

    /// Schreibt den Inhalt und danach alles, was dazugehört.
    fn fill(&self, p: &Path, n: &Node, file: Option<File>, content: Fill) -> Result<()> {
        let mut s = Parser::new(Mounted { path: p, ntfs: self.ntfs, file, named: None, extras: Extras::default(), small: vec![] });
        content(&mut s)?;
        s.complete()?;
        let mut s = s.to;
        drop(s.named);
        let link = !s.extras.reparse.is_empty();
        let mut rest = || finish(s.file.take(), std::mem::take(&mut s.small), n.size);
        // Eine Datei, die zum Verweis wurde, nimmt nichts mehr an
        let before = if link { rest() } else { Ok(()) };
        let bad = if self.ntfs {
            extras(p, n, &s.extras)
        } else if link {
            Err(anyhow!("Verknüpfungen gibt es auf diesem Dateisystem nicht"))
        } else {
            Ok(())
        };
        let written = if link { before } else { rest() };
        let attrib = n.mode & SETTABLE;
        if self.ntfs && (n.kind != Kind::File || attrib != ARCHIVE) {
            let _ = set(p, "attrib", &attrib.to_ne_bytes());
        }
        written.and(bad)
    }
}

fn extras(p: &Path, n: &Node, e: &Extras) -> Result<()> {
    // Eine Datei ohne ihre Rechte wäre schlimmer als eine Meldung
    let mut bad = vec![];
    let ea = extra(&e.extra).context("Zusatzattribute beschädigt")?;
    for (name, v) in [("ea", &ea), ("object_id", &e.object), ("acl", &e.rights), ("reparse_data", &e.reparse)] {
        if !v.is_empty()
            && let Err(e) = set(p, name, v)
        {
            bad.push(e);
        }
    }
    short_name(p, n);
    match bad.into_iter().next() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

type Fill<'a> = &'a mut dyn FnMut(&mut dyn Content) -> Result<()>;

impl Ntfs {
    pub fn new(root: &Path, ntfs: bool) -> Self {
        let (disk, left) = (Arc::new(Disk { root: root.into(), ntfs }), Arc::new(Left::default()));
        let (work, todo) = bounded::<Work>(4 * WRITERS);
        let writer = |_| {
            let (disk, left, todo) = (disk.clone(), left.clone(), todo.clone());
            thread::spawn(move || {
                for Work(n, b) in todo {
                    let r = disk.write(&n, &mut |c| c.write_all(&b));
                    let mut st = lock(&left.state);
                    st.0.remove(&n.path);
                    if let Err(e) = r {
                        st.1.push((n.path, e));
                    }
                    left.done.notify_all();
                }
            })
        };
        let writers = (0..WRITERS).map(writer).collect();
        Self { disk, dirs: vec![], links: vec![], work: Some(work), writers, left }
    }

    /// Ein gefälschter Pfad darf nicht aus dem Volume herausführen.
    fn inside(&self, rel: &str) -> Result<()> {
        let good = rel.split('/').all(|p| plain(p) && !p.contains(['\\', ':']));
        ensure!(good && !self.links.iter().any(|l| rel == l || below(rel, l)), "unzulässiger Pfad im Backup, übersprungen");
        Ok(())
    }

    fn hand_over(&self, n: Node, b: Vec<u8>) -> Result<()> {
        lock(&self.left.state).0.insert(n.path.clone());
        self.work.as_ref().and_then(|w| w.send(Work(n, b)).ok()).context("Schreiben beendet")
    }
}

impl Drop for Ntfs {
    fn drop(&mut self) {
        self.work = None;
        // Danach wird das Volume ausgehängt
        self.writers.drain(..).for_each(|w| drop(w.join()));
    }
}

impl Sink for Ntfs {
    fn late(&mut self) {
        self.left.wait(|busy| !busy.is_empty());
        for n in self.dirs.drain(..).rev() {
            self.disk.times(&self.disk.path(&n.path), &n);
        }
    }

    fn finish(&mut self) {
        self.late();
    }

    fn failed(&mut self) -> Vec<Failed> {
        std::mem::take(&mut lock(&self.left.state).1)
    }

    fn write(&mut self, n: &Node, content: Fill) -> Result<()> {
        if !n.path.is_empty() {
            self.inside(&n.path)?;
        }
        if n.kind == Kind::Hardlink {
            self.inside(&n.link)?;
            self.left.wait(|busy| busy.contains(&n.link));
            return self.hand_over(n.clone(), vec![]);
        }
        let own = Node { chunks: vec![], inline: None, ..n.clone() };
        if n.kind == Kind::Dir {
            let p = self.disk.path(&n.path);
            match fs::create_dir(&p) {
                Err(e) if !p.is_dir() => return Err(e.into()),
                _ => {}
            }
            self.dirs.push(own.clone());
        } else if n.size > LIGHT || n.stream_size > 2 {
            // Auch viele Blöcke: Ein Datenstrom daneben zählt nicht zur Größe
            return self.disk.write(n, content);
        }
        let mut b = vec![];
        content(&mut b)?;
        if !is_link(&b) {
            return self.hand_over(own, b);
        }
        // Dahinter darf nichts kommen, auch wenn es gleich an der Reihe ist
        self.links.push(n.path.clone());
        self.disk.write(n, &mut |c| c.write_all(&b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(id: u32, name: &str, data: &[u8]) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let head = [id, 0, data.len() as u32, 0, name.len() as u32].map(u32::to_le_bytes).concat();
        [&head, &name, data].concat()
    }

    fn node(path: &str, kind: Kind) -> Node {
        Node { path: path.into(), kind, ..Node::default() }
    }

    #[test]
    fn any_pieces() {
        let dir = std::env::temp_dir().join(format!("bastion-ntfs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let block = |at: u64, d: &[u8]| stream(SPARSE_BLOCK, "", &[&at.to_le_bytes()[..], d].concat());
        let b = [stream(RIGHTS, "", b"Rechte"), stream(DATA, "", b"ab"), stream(NAMED, ":zone:$DATA", b"weg"), block(4, b"cd")].concat();
        for step in [1, 7, 1000] {
            let mut t = Ntfs::new(&dir, false);
            let name = format!("d{step}");
            let n = Node { size: 8, mtime: 1_700_000_000_000_000_000, ..node(&name, Kind::File) };
            t.write(&n, &mut |c| b.chunks(step).try_for_each(|p| c.write_all(p))).unwrap();
            t.finish();
            assert_eq!(fs::read(dir.join(&name)).unwrap(), b"ab\0\0cd\0\0");
            let half = Node { path: format!("h{step}"), ..n };
            assert!(t.write(&half, &mut |c| c.write_all(&b[..b.len() - 1])).is_err());
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn many_at_once() {
        let dir = std::env::temp_dir().join(format!("bastion-ntfs-viele-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let at = 1_700_000_000_000_000_000;
        let mut t = Ntfs::new(&dir, false);
        let mut put = |n: Node, b: Vec<u8>| t.write(&Node { mtime: at, ..n }, &mut |c| c.write_all(&b));
        for d in ["a", "a/b", "c"] {
            put(node(d, Kind::Dir), vec![]).unwrap();
            for i in 0..200 {
                let text = format!("{d}{i}");
                put(Node { size: text.len() as i64, ..node(&format!("{d}/f{i}"), Kind::File) }, stream(DATA, "", text.as_bytes())).unwrap();
                put(Node { link: format!("{d}/f{i}"), ..node(&format!("{d}/h{i}"), Kind::Hardlink) }, vec![]).unwrap();
            }
        }
        // Gibt es schon, und eine Verknüpfung. Beides scheitert erst beim Schreiben
        put(node("a/f1", Kind::File), vec![]).unwrap();
        assert!(put(node("raus", Kind::Dir), stream(REPARSE, "", b"Ziel")).is_err());
        assert!(put(node("raus/x", Kind::File), vec![]).is_err());
        t.finish();
        let failed: Vec<_> = t.failed().into_iter().map(|f| f.0).collect();
        assert_eq!(failed, ["a/f1"]);
        for d in ["a", "a/b", "c"] {
            assert_eq!(fs::read_to_string(dir.join(format!("{d}/h199"))).unwrap(), format!("{d}199"));
            assert_eq!(
                fs::metadata(dir.join(d)).unwrap().modified().unwrap(),
                std::time::UNIX_EPOCH + std::time::Duration::from_nanos(at as u64)
            );
        }
        assert!(!dir.join("raus/x").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn links_are_seen() {
        let (plain, link) = (stream(DATA, "", b"abc"), stream(REPARSE, "", b"Ziel"));
        assert!(!is_link(b"") && !is_link(&plain) && !is_link(&[&plain[..], &plain].concat()));
        assert!(is_link(&link) && is_link(&[&plain[..], &link].concat()) && is_link(&plain[..21]) && is_link(&[0; 5]));
        assert!(is_link(&[&[DATA, 0, u32::MAX, u32::MAX, 9].map(u32::to_le_bytes).concat()[..], b"x"].concat()));
    }

    #[test]
    fn short_names() {
        assert!(needs_short("daten/Lange Datei.txt", "LANGED~1.TXT") && needs_short("a.b.c", "AB~1.C"));
        for (path, short) in [("daten/last.mdf", "LAST.MDF"), ("Büro", "BÜRO"), ("daten/x", ""), ("", "X")] {
            assert!(!needs_short(path, short), "{path}");
        }
    }

    #[test]
    fn extras() {
        let first = [&[16, 0, 0, 0, 0, 2, 3, 0][..], b"AB\0xyz", &[0; 2]].concat();
        let last = |next: u8| [&[next, 0, 0, 0, 0, 1, 1, 0][..], b"C\0v"].concat();
        assert_eq!(extra(&[&first[..], &last(0)].concat()).unwrap(), [&first[..], &last(12), &[0]].concat());
        assert_eq!(extra(b"").unwrap(), b"");
        assert!(extra(&first[..12]).is_none() && extra(&last(200)).is_none());
    }

    #[test]
    fn stays_inside() {
        let dir = std::env::temp_dir().join(format!("bastion-ntfs-in-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut t = Ntfs::new(&dir, false);
        t.links.push("raus".into());
        for bad in ["../x", "/x", "a/../x", "a\\b", "a:b", "raus/x", "raus", "a//b"] {
            assert!(t.write(&node(bad, Kind::File), &mut |_| Ok(())).is_err(), "{bad}");
            assert!(t.write(&Node { link: bad.into(), ..node("hart", Kind::Hardlink) }, &mut |_| Ok(())).is_err(), "{bad}");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Spielt eine Exportdatei auf ein eingehängtes Laufwerk zurück und zeigt,
    /// wie schnell es geht: BASTION_FILE=… BASTION_TO=… BASTION_KEY=…
    #[test]
    #[ignore = "braucht eine Exportdatei und ein Laufwerk"]
    fn speed() {
        let var = |n: &str| std::env::var(n).unwrap();
        let r = bastion_core::bundle::Reader::open(&var("BASTION_FILE"), &var("BASTION_KEY")).unwrap();
        let v = r.snapshot.volumes.iter().max_by_key(|v| v.bytes).unwrap();
        let to = var("BASTION_TO");
        let mut new = (!Path::new(&to).is_dir()).then(|| fresh::Fresh::new(Path::new(&to)).unwrap());
        let mut old;
        let t: &mut dyn Sink = match &mut new {
            Some(n) => n,
            None => {
                old = Ntfs::new(Path::new(&to), true);
                &mut old
            }
        };
        let (begun, mut last) = (std::time::Instant::now(), 0);
        let st = crate::restore::volume(&|id| r.get(id), v, t, &[], &Default::default(), &mut |st| {
            let s = begun.elapsed().as_secs();
            if s >= last + 5 {
                last = s;
                println!("{s:4} s  {:6} Dateien  {:5} MiB", st.files, st.bytes >> 20);
            }
        })
        .unwrap();
        println!("{:.1} s, {} Dateien, {} Fehler {:?}", begun.elapsed().as_secs_f64(), st.files, st.errors, st.named.first());
        if let Some(mut n) = new {
            n.build().unwrap();
            println!("{:.1} s mit Abschluss", begun.elapsed().as_secs_f64());
        }
    }
}
