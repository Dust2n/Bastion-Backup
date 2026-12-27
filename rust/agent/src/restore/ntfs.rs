//! Schreibt ein Volume von Windows unter Linux. Die Dateien kommen als Strom
//! von `BackupRead`, Rechte und alles Weitere nimmt `ntfs-3g` als erweiterte
//! Attribute an.
//!
//! Nur für frisch formatierte Platten im Rettungssystem: Dort gibt es nichts,
//! das zu ersetzen oder zu erhalten wäre.

use super::{Content, Sink, below, plain};
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::model::{Kind, Node};
use rustix::fs::{XattrFlags, lsetxattr};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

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
const REPARSE_POINT: u32 = 0x400;
/// Sekunden von 1601 bis 1970 in Schritten zu 100 ns.
const EPOCH: i64 = 116_444_736_000_000_000;

pub struct Ntfs {
    root: PathBuf,
    /// Auf FAT und exFAT gibt es nur Inhalt und Zeiten.
    ntfs: bool,
    /// Ordner, deren Zeiten noch zu setzen sind.
    dirs: Vec<(String, Node)>,
    /// Der letzte Ordner, der eine Verknüpfung ist. Dahinter kommt nichts.
    links: Vec<String>,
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

/// Zerlegt den Strom, der in beliebigen Stücken kommt.
struct Parser<'a> {
    path: &'a Path,
    ntfs: bool,
    file: Option<File>,
    named: Option<File>,
    state: State,
    held: Vec<u8>,
    extras: Extras,
    /// Kleiner Inhalt und kleine Datenströme (mit Pfad). Sie kommen zuletzt:
    /// Sonst liegen sie schon im Dateieintrag, und für die Zusatzattribute
    /// müsste ntfs-3g den Namen auslagern. Windows hält das für beschädigt.
    small: Vec<(Option<PathBuf>, Vec<u8>)>,
}

/// So groß ist ein Dateieintrag. Größerer Inhalt liegt immer daneben.
const RECORD: u64 = 1024;

impl Parser<'_> {
    /// Sammelt, bis `n` Bytes da sind.
    fn take(&mut self, b: &mut &[u8], n: usize) -> Option<Vec<u8>> {
        let part = (n - self.held.len()).min(b.len());
        self.held.extend(&b[..part]);
        *b = &b[part..];
        (self.held.len() == n).then(|| std::mem::take(&mut self.held))
    }

    fn begin(&mut self, id: u32, name: &[u8], size: u64) -> Result<()> {
        self.named = None;
        if id == NAMED && self.ntfs {
            let units: Vec<_> = name.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            let name = String::from_utf16(&units).context("Name eines Datenstroms")?;
            // `:name:$DATA`
            let name = name.trim_start_matches(':').split(':').next().unwrap_or_default();
            ensure!(plain(name), "unzulässiger Name eines Datenstroms");
            let mut p = self.path.as_os_str().to_owned();
            p.push(format!(":{name}"));
            if size < RECORD {
                self.small.push((Some(p.into()), vec![]));
            } else {
                self.named = Some(File::create(p).context("Datenstrom")?);
            }
        }
        if id == DATA && size < RECORD {
            self.small.push((None, vec![]));
        }
        ensure!(![RIGHTS, EXTRA, OBJECT, REPARSE].contains(&id) || size <= 1 << 20, "Datenstrom beschädigt");
        self.state = match (id, size) {
            (SPARSE_BLOCK, 8..) => State::Offset { left: size - 8 },
            (_, 0) => State::Head,
            (DATA | NAMED, ..RECORD) if id == DATA || self.ntfs => State::Body { id: SMALL, left: size },
            _ => State::Body { id, left: size },
        };
        Ok(())
    }

    fn body(&mut self, id: u32, b: &[u8]) -> Result<()> {
        let e = &mut self.extras;
        match id {
            DATA | SPARSE_BLOCK => self.file.as_mut().context("Ordner mit Inhalt")?.write_all(b)?,
            NAMED => self.named.iter_mut().try_for_each(|f| f.write_all(b))?,
            SMALL => self.small.last_mut().into_iter().for_each(|(_, s)| s.extend(b)),
            RIGHTS => e.rights.extend(b),
            EXTRA => e.extra.extend(b),
            OBJECT => e.object.extend(b),
            REPARSE => e.reparse.extend(b),
            _ => {}
        }
        Ok(())
    }
}

impl Content for Parser<'_> {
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
                    self.file.as_mut().context("Ordner mit Inhalt")?.seek(SeekFrom::Start(at))?;
                    self.state = if left == 0 { State::Head } else { State::Body { id: SPARSE_BLOCK, left } };
                }
                State::Body { id, left } => {
                    let n = left.min(b.len() as u64);
                    let (now, rest) = b.split_at(n as usize);
                    self.body(id, now)?;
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
    if let Some(f) = file {
        f.set_len(size.max(0) as u64)?; // endet sie mit einer Lücke, fehlt noch etwas
    }
    Ok(())
}

impl Ntfs {
    pub fn new(root: &Path, ntfs: bool) -> Self {
        Self { root: root.into(), ntfs, dirs: vec![], links: vec![] }
    }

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

    /// Setzt die Zeiten der Ordner, in denen `next` nicht mehr liegt.
    fn leave(&mut self, next: Option<&str>) {
        while let Some((rel, n)) = self.dirs.pop_if(|(rel, _)| next.is_none_or(|p| p != rel && !below(p, rel))) {
            self.times(&self.path(&rel), &n);
        }
    }

    /// Ein gefälschter Pfad darf nicht aus dem Volume herausführen.
    fn inside(&self, rel: &str) -> Result<()> {
        let good = rel.split('/').all(|p| plain(p) && !p.contains(['\\', ':']));
        ensure!(good && !self.links.iter().any(|l| rel == l || below(rel, l)), "unzulässiger Pfad im Backup, übersprungen");
        Ok(())
    }

    /// Schreibt den Inhalt und danach alles, was dazugehört.
    fn fill(&mut self, p: &Path, n: &Node, file: Option<File>, content: Fill) -> Result<()> {
        let mut s = Parser {
            path: p,
            ntfs: self.ntfs,
            file,
            named: None,
            state: State::Head,
            held: vec![],
            extras: Extras::default(),
            small: vec![],
        };
        content(&mut s)?;
        ensure!(matches!(s.state, State::Head) && s.held.is_empty(), "Datei im Backup unvollständig");
        drop(s.named);
        let link = !s.extras.reparse.is_empty();
        let mut rest = || finish(s.file.take(), std::mem::take(&mut s.small), n.size);
        // Eine Datei, die zum Verweis wurde, nimmt nichts mehr an
        let before = if link { rest() } else { Ok(()) };
        let bad = if self.ntfs {
            self.extras(p, n, &s.extras)
        } else if link {
            Err(anyhow!("Verknüpfungen gibt es auf diesem Dateisystem nicht"))
        } else {
            Ok(())
        };
        let written = if link { before } else { rest() };
        if self.ntfs {
            let _ = set(p, "attrib", &(n.mode & SETTABLE).to_ne_bytes());
        }
        written.and(bad)
    }

    fn extras(&mut self, p: &Path, n: &Node, e: &Extras) -> Result<()> {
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
        if !e.reparse.is_empty() && n.kind == Kind::Dir {
            self.links.push(n.path.clone());
        }
        short_name(p, n);
        match bad.into_iter().next() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

type Fill<'a> = &'a mut dyn FnMut(&mut dyn Content) -> Result<()>;

impl Sink for Ntfs {
    fn late(&mut self) {
        self.leave(None);
    }

    fn finish(&mut self) {
        self.leave(None);
    }

    fn write(&mut self, n: &Node, content: Fill) -> Result<()> {
        self.leave(Some(&n.path));
        if !n.path.is_empty() {
            self.inside(&n.path)?;
        }
        let p = self.path(&n.path);
        match n.kind {
            Kind::Dir => {
                if !p.is_dir() {
                    fs::create_dir(&p)?;
                }
                if n.mode & REPARSE_POINT == 0 {
                    self.dirs.push((n.path.clone(), Node { path: n.path.clone(), ..Node { chunks: vec![], inline: None, ..n.clone() } }));
                }
                self.fill(&p, n, None, content)?;
                if n.mode & REPARSE_POINT != 0 {
                    self.times(&p, n);
                }
            }
            Kind::File => {
                let f = OpenOptions::new().write(true).create_new(true).open(&p)?;
                let r = self.fill(&p, n, Some(f), content);
                self.times(&p, n);
                r?;
            }
            Kind::Hardlink => {
                self.inside(&n.link)?;
                fs::hard_link(self.path(&n.link), &p).with_context(|| format!("Hardlink auf {}", n.link))?;
                if self.ntfs {
                    short_name(&p, n);
                }
            }
            _ => bail!("gibt es in Backups von Windows nicht"),
        }
        Ok(())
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
            assert_eq!(fs::read(dir.join(&name)).unwrap(), b"ab\0\0cd\0\0");
            let half = Node { path: format!("h{step}"), ..n };
            assert!(t.write(&half, &mut |c| c.write_all(&b[..b.len() - 1])).is_err());
        }
        fs::remove_dir_all(&dir).unwrap();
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
}
