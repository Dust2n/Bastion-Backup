//! Liest einen Ordner mit allen Angaben, die Linux dazu kennt.

use super::ntfs::{self, Entry};
use crate::exclude::Excludes;
use bastion_core::model::{Blob, Kind, Node};
use rustix::fs::{FileType, Mode, OFlags, Stat, lgetxattr, lgetxattr_query, llistxattr, llistxattr_query, lstat};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Wo der Inhalt eines Eintrags steht.
pub enum Place {
    File(PathBuf),
    /// Auf einem Volume von Windows.
    Windows(Entry),
}

impl Place {
    pub fn other_way(&mut self) -> bool {
        false
    }

    pub fn open(&self) -> io::Result<Box<dyn io::Read>> {
        let path = match self {
            Self::File(p) => p,
            Self::Windows(e) => return Ok(e.open()?),
        };
        // NONBLOCK: Wird die Datei gerade durch eine Pipe ersetzt, nicht warten.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NOATIME | OFlags::NONBLOCK | OFlags::CLOEXEC;
        Ok(Box::new(fs::File::from(rustix::fs::open(path, flags, Mode::empty())?)))
    }
}

struct Walk<'a, F, E> {
    skip: &'a Excludes,
    /// Bekommt jeden Eintrag, bei Dateien auch, wo ihr Inhalt steht.
    /// `false` bricht ab.
    entry: F,
    error: E,
    links: HashMap<(u64, u64), String>,
}

fn node(rel: String, st: &Stat) -> Node {
    let ns = |s: i64, n: u64| s.saturating_mul(1_000_000_000).saturating_add(n as i64);
    Node {
        path: rel,
        mode: st.st_mode & 0o7777,
        uid: st.st_uid,
        gid: st.st_gid,
        mtime: ns(st.st_mtime, st.st_mtime_nsec),
        atime: ns(st.st_atime, st.st_atime_nsec),
        ctime: ns(st.st_ctime, st.st_ctime_nsec),
        file_id: format!("{:x}:{:x}", st.st_dev, st.st_ino),
        ..Node::default()
    }
}

fn xattrs(p: &Path) -> BTreeMap<String, Blob> {
    let mut out = BTreeMap::new();
    let Ok(n @ 1..) = llistxattr_query(p) else { return out };
    let mut names = vec![0; n];
    let Ok(n) = llistxattr(p, &mut names[..]) else { return out };
    for name in names[..n].split(|&b| b == 0).filter(|n| !n.is_empty()) {
        let Ok(size) = lgetxattr_query(p, name) else { continue };
        let mut v = vec![0; size];
        let Ok(size) = lgetxattr(p, name, &mut v[..]) else { continue };
        v.truncate(size);
        out.insert(String::from_utf8_lossy(name).into_owned(), Blob(v));
    }
    out
}

/// Das Format kennt nur Unicode-Namen. Andere Bytes stehen als `%FF` im
/// Namen, so bleiben auch zwei solche Dateien verschieden.
pub fn unicode(name: &[u8]) -> String {
    let mut out = String::new();
    for c in name.utf8_chunks() {
        out += c.valid();
        c.invalid().iter().for_each(|b| out += &format!("%{b:02X}"));
    }
    out
}

/// Liest alles unter `root`, aber keine anderen Dateisysteme. `windows`: Es
/// ist ein Volume von Windows.
pub fn walk<F, E>(windows: bool, root: &Path, skip: &Excludes, entry: F, error: E) -> io::Result<Option<String>>
where
    F: FnMut(Node, Option<Place>) -> bool,
    E: FnMut(&str, io::Error),
{
    if windows { ntfs::walk(root, skip, entry, error) } else { Walk { skip, entry, error, links: HashMap::new() }.run(root) }?;
    Ok(None)
}

impl<F, E> Walk<'_, F, E>
where
    F: FnMut(Node, Option<Place>) -> bool,
    E: FnMut(&str, io::Error),
{
    fn run(mut self, root: &Path) -> io::Result<()> {
        let st = lstat(root)?;
        let mut n = node(String::new(), &st);
        n.kind = Kind::Dir;
        n.xattrs = xattrs(root);
        if (self.entry)(n, None) {
            self.dir(root, "", st.st_dev);
        }
        Ok(())
    }

    fn dir(&mut self, abs: &Path, rel: &str, dev: u64) -> bool {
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
            let p = abs.join(&name);
            let shown = unicode(name.as_bytes());
            let child = if rel.is_empty() { shown } else { format!("{rel}/{shown}") };
            if self.skip.matches(&child) {
                continue;
            }
            if name.to_str().is_none() {
                (self.error)(&child, io::Error::other("Name ist kein gültiges Unicode, wird umbenannt gesichert"));
            }
            match self.one(&p, child, dev) {
                Ok(true) => {}
                Ok(false) => return false,
                Err((rel, e)) => (self.error)(&rel, e),
            }
        }
        true
    }

    fn one(&mut self, p: &Path, rel: String, dev: u64) -> Result<bool, (String, io::Error)> {
        let st = match lstat(p) {
            Ok(st) => st,
            Err(e) => return Err((rel, e.into())),
        };
        let mut n = node(rel, &st);
        n.xattrs = xattrs(p);
        let mut content = None;
        match FileType::from_raw_mode(st.st_mode) {
            FileType::Directory => {
                n.kind = Kind::Dir;
                let rel = n.path.clone();
                return Ok((self.entry)(n, None) && (st.st_dev != dev || self.dir(p, &rel, dev)));
            }
            FileType::RegularFile => {
                let first = (st.st_nlink > 1).then(|| self.links.get(&(st.st_dev, st.st_ino))).flatten();
                if let Some(first) = first {
                    (n.kind, n.link) = (Kind::Hardlink, first.clone());
                } else {
                    if st.st_nlink > 1 {
                        self.links.insert((st.st_dev, st.st_ino), n.path.clone());
                    }
                    n.size = st.st_size;
                    n.sparse = st.st_size >= 64 << 10 && st.st_blocks * 512 < st.st_size;
                    content = Some(Place::File(p.to_owned()));
                }
            }
            FileType::Symlink => {
                n.kind = Kind::Symlink;
                match fs::read_link(p) {
                    Ok(l) => n.link = l.to_string_lossy().into_owned(),
                    Err(e) => return Err((n.path, e)),
                }
            }
            FileType::CharacterDevice => (n.kind, n.rdev) = (Kind::Char, st.st_rdev),
            FileType::BlockDevice => (n.kind, n.rdev) = (Kind::Block, st.st_rdev),
            FileType::Fifo => n.kind = Kind::Fifo,
            // Sockets legen die Programme selbst wieder an
            _ => return Ok(true),
        }
        Ok((self.entry)(n, content))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names() {
        assert_eq!(super::unicode("Grüße".as_bytes()), "Grüße");
        assert_ne!(super::unicode(b"a\xfc"), super::unicode(b"a\xf6"));
    }
}
