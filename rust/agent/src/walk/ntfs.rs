//! Durchläuft unter Linux ein Volume von Windows, das `ntfs-3g` nur zum
//! Lesen eingehängt hat. Der Inhalt einer Datei ist derselbe Strom, den
//! unter Windows `BackupRead` liefert.

use super::mft::{Reader, Stream, Volume};
use super::os::Place;
use super::stream::{DEDUPLICATED, Exact, PACKED, PACKED_DATA, Packed, Part, extra, head, int, ordered, plain, tag};
use super::unicode;
use crate::exclude::Excludes;
use crate::system::run;
use bastion_core::model::{Kind, Node};
use rustix::fs::{lgetxattr, lstat};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const DIRECTORY: u32 = 0x10;
const SPARSE: u32 = 0x200;
const REPARSE: u32 = 0x400;
const OFFLINE: u32 = 0x1000;
const ENCRYPTED: u32 = 0x4000;
/// Der Inhalt käme erst aus dem Netz.
const RECALL: u32 = 0x40_0000;
/// Auf der Platte: Die Datei hat Zusatzattribute. Windows zeigt es nicht.
const HAS_EXTRA: u32 = 0x4_0000;
/// Sekunden von 1601 bis 1970 in Schritten zu 100 ns.
const EPOCH: i64 = 116_444_736_000_000_000;
const PART: u64 = 1 << 20;

fn xattr(p: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    let mut b = vec![0; 4096];
    loop {
        match lgetxattr(p, name, &mut b[..]) {
            Ok(n) => {
                b.truncate(n);
                return Ok(Some(b));
            }
            Err(rustix::io::Errno::RANGE) if b.len() < 1 << 16 => b.resize(1 << 16, 0),
            Err(rustix::io::Errno::NODATA) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
}

/// Die belegten Teile einer Datei mit Lücken.
struct Sparse {
    vol: Arc<Volume>,
    s: Stream,
    at: u64,
    done: bool,
    held: Cursor<Vec<u8>>,
}

impl Read for Sparse {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.held.read(b)?;
            if n > 0 || b.is_empty() || self.done {
                return Ok(n);
            }
            let (at, len) = self.vol.next(&self.s, self.at, PART)?.unwrap_or_else(|| {
                self.done = true; // am Ende steht nur die Größe
                (self.s.size, 0)
            });
            let mut part = head(9, 8, len + 8, "");
            part.extend(at.to_le_bytes());
            let from = part.len();
            part.resize(from + len as usize, 0);
            self.vol.read(&self.s, at, &mut part[from..])?;
            self.at = at + len;
            self.held = Cursor::new(part);
        }
    }
}

/// Wo eine Datei steht und was vor dem Lesen schon bekannt ist.
pub struct Entry {
    vol: Arc<Volume>,
    path: PathBuf,
    id: u64,
    attributes: u32,
    size: u64,
    reparse: Vec<u8>,
}

impl Entry {
    fn stream(&self, name: &str) -> io::Result<Stream> {
        self.vol.find(self.id, name)?.ok_or_else(|| io::Error::other("Inhalt nicht gefunden"))
    }

    fn data(&self, out: &mut Vec<Part>) -> io::Result<()> {
        let tag = tag(&self.reparse);
        if self.attributes & DIRECTORY != 0 || self.size == 0 || !self.reparse.is_empty() && !plain(tag) {
            return Ok(());
        }
        // Gepackte Lücken liest nur `ntfs-3g`
        if self.attributes & SPARSE != 0
            && self.reparse.is_empty()
            && let Some(s) = Some(self.stream("")?).filter(|s| !s.closed)
        {
            out.push(Box::new(Cursor::new(head(1, 8, 0, ""))));
            out.push(Box::new(Sparse { vol: self.vol.clone(), s, at: 0, done: false, held: Cursor::default() }));
            return Ok(());
        }
        out.push(Box::new(Cursor::new(head(1, 0, self.size, ""))));
        let left = self.size;
        out.push(match tag {
            PACKED => Box::new(Exact { r: Packed::new(self.vol.clone(), self.stream(PACKED_DATA)?, self.size, &self.reparse)?, left }),
            0 => Box::new(Exact { r: File::open(&self.path)?, left }),
            _ => Box::new(Exact { r: Reader::new(self.vol.clone(), self.stream("")?), left }),
        });
        Ok(())
    }

    pub fn open(&self) -> io::Result<Part> {
        let mut out: Vec<Part> = vec![];
        let get = |name: &str| xattr(&self.path, name);
        let small = |out: &mut Vec<Part>, id, attributes, b: Vec<u8>| {
            out.push(Box::new(Cursor::new([head(id, attributes, b.len() as u64, ""), b].concat())));
        };
        let rights = get("system.ntfs_acl")?.ok_or_else(|| io::Error::other("Rechte nicht lesbar"))?;
        small(&mut out, 3, 2, ordered(&rights).unwrap_or(rights));
        self.data(&mut out)?;
        if let Some(b) = get("system.ntfs_ea")? {
            small(&mut out, 2, 0, extra(b).ok_or_else(|| io::Error::other("Zusatzattribute beschädigt"))?);
        }
        let names = get("ntfs.streams.list")?.unwrap_or_default();
        for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
            let name = std::str::from_utf8(name).map_err(io::Error::other)?;
            if name == PACKED_DATA && tag(&self.reparse) == PACKED {
                continue;
            }
            // Bei Verknüpfungen gibt `ntfs-3g` auch die übrigen Ströme nicht her
            let (size, r): (_, Part) = if self.reparse.is_empty() {
                let mut p = self.path.clone().into_os_string();
                p.push(format!(":{name}"));
                let f = File::open(p)?;
                (f.metadata()?.len(), Box::new(f))
            } else {
                let s = self.stream(name)?;
                (s.size, Box::new(Reader::new(self.vol.clone(), s)))
            };
            out.push(Box::new(Cursor::new(head(4, 0, size, &format!(":{name}:$DATA")))));
            out.push(Box::new(Exact { r, left: size }));
        }
        if let Some(mut b) = get("system.ntfs_object_id")? {
            b.resize(64, 0);
            small(&mut out, 7, 0, b);
        }
        if !self.reparse.is_empty() && !plain(tag(&self.reparse)) {
            small(&mut out, 8, 0, self.reparse.clone());
        }
        let none: Part = Box::new(io::empty());
        Ok(out.into_iter().rev().fold(none, |after, p| Box::new(p.chain(after))))
    }
}

struct Walk<'a, F, E> {
    vol: Arc<Volume>,
    skip: &'a Excludes,
    entry: F,
    error: E,
    links: HashMap<u64, String>,
}

/// Liest alles unter `root`.
pub fn walk<F, E>(root: &Path, skip: &Excludes, entry: F, error: E) -> io::Result<()>
where
    F: FnMut(Node, Option<Place>) -> bool,
    E: FnMut(&str, io::Error),
{
    let dev = run("findmnt", &["-nro", "SOURCE", "--mountpoint", &root.to_string_lossy()]).map_err(io::Error::other)?;
    let vol = Arc::new(Volume::open(Path::new(dev.trim()))?);
    let mut w = Walk { vol, skip, entry, error, links: HashMap::new() };
    let (n, e) = w.look(root, String::new())?;
    if (w.entry)(n, Some(Place::Windows(e))) {
        w.dir(root, "");
    }
    Ok(())
}

impl<F, E> Walk<'_, F, E>
where
    F: FnMut(Node, Option<Place>) -> bool,
    E: FnMut(&str, io::Error),
{
    fn look(&self, p: &Path, rel: String) -> io::Result<(Node, Entry)> {
        let missing = || io::Error::other("Angaben zur Datei nicht lesbar");
        let st = lstat(p)?;
        let mut attributes = int(&xattr(p, "system.ntfs_attrib")?.ok_or_else(missing)?, 0).ok_or_else(missing)?;
        let times = xattr(p, "system.ntfs_times")?.filter(|t| t.len() >= 32).ok_or_else(missing)?;
        let time = |i: usize| {
            let t = i64::from_le_bytes(times[8 * i..][..8].try_into().unwrap_or_default());
            if t == 0 { 0 } else { (t - EPOCH).saturating_mul(100) }
        };
        let reparse = if attributes & REPARSE == 0 { vec![] } else { xattr(p, "system.ntfs_reparse_data")?.unwrap_or_default() };
        attributes &= !HAS_EXTRA;
        let (dir, tag) = (attributes & DIRECTORY != 0, tag(&reparse));
        let e = Entry { vol: self.vol.clone(), path: p.into(), id: st.st_ino, attributes, size: 0, reparse };
        let refuse = |why| Err(io::Error::other(why));
        let size = match tag {
            _ if dir => 0,
            _ if attributes & ENCRYPTED != 0 => return refuse("EFS-verschlüsselte Datei wird nicht gesichert"),
            DEDUPLICATED => return refuse("dedupliziert, nur das Windows-Rettungssystem kann das lesen"),
            0 => st.st_size as u64,
            _ if plain(tag) && tag != PACKED && attributes & (OFFLINE | RECALL) != 0 => return refuse("liegt nur in der Cloud"),
            _ if plain(tag) => e.stream("")?.size,
            _ => 0,
        };
        if !dir && plain(tag) {
            attributes &= !(REPARSE | SPARSE);
        }
        let mut n = Node {
            path: rel,
            mode: attributes,
            btime: time(0),
            mtime: time(1),
            atime: time(2),
            ctime: time(3),
            size: size as i64,
            file_id: format!("{:x}", st.st_ino),
            kind: if dir { Kind::Dir } else { Kind::File },
            ..Node::default()
        };
        // Mit mehreren Namen verrät `ntfs-3g` den kurzen nicht
        if let Ok(Some(s)) = xattr(p, "system.ntfs_dos_name") {
            let s = String::from_utf8_lossy(&s).into_owned();
            // Wie unter Windows: nur, wenn er ein anderer ist
            if !p.file_name().is_some_and(|f| f.to_string_lossy() == s) {
                n.short = s;
            }
        }
        if !dir && st.st_nlink > 1 && self.links.contains_key(&st.st_ino) {
            (n.kind, n.link, n.size) = (Kind::Hardlink, self.links[&st.st_ino].clone(), 0);
        }
        Ok((n, Entry { size, ..e }))
    }

    fn dir(&mut self, abs: &Path, rel: &str) -> bool {
        let names = fs::read_dir(abs).and_then(|d| d.map(|e| Ok(e?.file_name())).collect::<io::Result<Vec<_>>>());
        let mut names = match names {
            Ok(n) => n,
            Err(e) => {
                (self.error)(rel, e);
                return true;
            }
        };
        names.sort_unstable();
        for name in names {
            let shown = unicode(name.as_bytes());
            let child = if rel.is_empty() { shown } else { format!("{rel}/{shown}") };
            if self.skip.matches(&child) {
                continue;
            }
            if name.to_str().is_none() {
                (self.error)(&child, io::Error::other("Name ist kein gültiges Unicode, wird umbenannt gesichert"));
            }
            let p = abs.join(&name);
            let (n, e) = match self.look(&p, child.clone()) {
                Ok(l) => l,
                Err(e) => {
                    (self.error)(&child, e);
                    continue;
                }
            };
            let go = match n.kind {
                Kind::Hardlink => (self.entry)(n, None),
                Kind::Dir => {
                    // Hinter einer Verknüpfung liegt ein anderer Ordner
                    let end = e.attributes & REPARSE != 0 && !plain(tag(&e.reparse));
                    (self.entry)(n, Some(Place::Windows(e))) && (end || self.dir(&p, &child))
                }
                _ => {
                    self.links.insert(e.id, child);
                    (self.entry)(n, Some(Place::Windows(e)))
                }
            };
            if !go {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Liest ein ganzes Volume: `BASTION_NTFS=/mnt/windows`. Mit
    /// `BASTION_SUMS=Ordner` nennt er dort die Prüfsummen der Inhalte.
    #[test]
    #[ignore = "braucht ein eingehängtes Windows"]
    fn real() {
        let root = std::env::var("BASTION_NTFS").unwrap();
        let sums = std::env::var("BASTION_SUMS").unwrap_or_default();
        let (tx, rx) = crossbeam_channel::bounded::<(Node, Place)>(1000);
        std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    let (rx, sums) = (rx.clone(), &sums);
                    s.spawn(move || {
                        let (mut bytes, mut bad) = (0u64, 0);
                        for (n, p) in rx {
                            let mut b = vec![];
                            let r = p.open().and_then(|mut r| {
                                if n.size > 1 << 30 { io::copy(&mut r, &mut io::sink()) } else { r.read_to_end(&mut b).map(|n| n as u64) }
                            });
                            match r {
                                Ok(n) => bytes += n,
                                Err(e) => {
                                    bad += 1;
                                    println!("FEHLER {}: {e}", n.path);
                                }
                            }
                            if !sums.is_empty() && n.path.starts_with(sums.as_str()) && n.kind == Kind::File && n.size > 0 {
                                let at = 20 + u64::from(int(&b, 8).unwrap()) as usize + 20;
                                let data = b.get(at..at + n.size as usize).unwrap_or_default();
                                println!("SUMME {} {} {}", n.path, n.size, bastion_core::hex(&bastion_core::model::Id::of(data).0));
                            }
                        }
                        (bytes, bad)
                    })
                })
                .collect();
            drop(rx);
            let (mut n, mut bad) = (0, 0);
            walk(
                Path::new(&root),
                &Excludes::new(true),
                |node, p| {
                    n += 1;
                    p.is_none_or(|p| tx.send((node, p)).is_ok())
                },
                |p, e| {
                    bad += 1;
                    println!("FEHLER {p}: {e}");
                },
            )
            .unwrap();
            drop(tx);
            let all: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
            println!(
                "{n} Einträge, {bad} + {} Fehler, {} Bytes",
                all.iter().map(|a| a.1).sum::<i32>(),
                all.iter().map(|a| a.0).sum::<u64>()
            );
        });
    }
}
