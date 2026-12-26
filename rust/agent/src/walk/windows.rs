//! Durchläuft ein Volume von Windows. Der Inhalt einer Datei ist der Strom
//! von `BackupRead` mit Rechten, Daten und weiteren Strömen. Auch Ordner und
//! Verknüpfungen haben einen.

use crate::exclude::Excludes;
use crate::system::attribute::{DIRECTORY, ENCRYPTED, REPARSE, SPARSE};
use crate::system::verbatim;
use bastion_core::model::{Kind, Node};
use bastion_windows::file::{self, AUDIT, BACKUP, BackupReader, CONTROL, EXISTING, Found, NO_FOLLOW, READ, SEQUENTIAL, SHARE_ALL};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Von Windows komprimierte und deduplizierte Dateien liest man durch den
/// Filter: So kommen sie als gewöhnliche Dateien zurück, die jedes Volume kennt.
const FILTERED: [u32; 2] = [0x8000_0017, 0x8000_0013];

pub struct Place {
    path: PathBuf,
    flags: u32,
}

impl Place {
    fn new(path: PathBuf, follow: bool) -> Self {
        Self { path, flags: BACKUP | if follow { 0 } else { NO_FOLLOW } }
    }

    pub fn open(&self) -> io::Result<BackupReader> {
        let with = |access| file::open(&self.path, access, SHARE_ALL, EXISTING, self.flags | SEQUENTIAL);
        // Ohne das Recht dafür bleibt die Überwachungsliste weg
        with(READ | CONTROL | AUDIT).or_else(|_| with(READ | CONTROL)).map(BackupReader::new)
    }

    fn info(&self) -> io::Result<file::Info> {
        file::info(&file::open(&self.path, file::ATTRIBUTES, SHARE_ALL, EXISTING, self.flags)?)
    }
}

struct Walk<'a, F, E> {
    skip: &'a Excludes,
    entry: F,
    error: E,
    links: HashMap<String, String>,
}

fn node(rel: String, i: &file::Info) -> Node {
    Node {
        path: rel,
        mode: i.attributes,
        mtime: i.written,
        atime: i.read,
        ctime: i.changed,
        btime: i.created,
        file_id: i.id.clone(),
        ..Node::default()
    }
}

pub fn walk<F, E>(_windows: bool, root: &Path, skip: &Excludes, entry: F, error: E) -> io::Result<()>
where
    F: FnMut(Node, Option<Place>) -> bool,
    E: FnMut(&str, io::Error),
{
    Walk { skip, entry, error, links: HashMap::new() }.run(root)
}

impl<F, E> Walk<'_, F, E>
where
    F: FnMut(Node, Option<Place>) -> bool,
    E: FnMut(&str, io::Error),
{
    fn run(mut self, root: &Path) -> io::Result<()> {
        bastion_windows::system::enable_privileges();
        // Ohne Trennzeichen am Ende wäre es das Gerät statt der Wurzel
        let root = verbatim(root).join("");
        let place = Place::new(root.clone(), false);
        let n = Node { kind: Kind::Dir, ..node(String::new(), &place.info()?) };
        if (self.entry)(n, Some(place)) {
            self.dir(&root, "");
        }
        Ok(())
    }

    fn dir(&mut self, abs: &Path, rel: &str) -> bool {
        let mut all = match file::list(abs) {
            Ok(l) => l,
            Err(e) => {
                (self.error)(rel, e);
                return true;
            }
        };
        all.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        for f in all {
            let name = f.name.to_string_lossy();
            let child = if rel.is_empty() { name.clone().into_owned() } else { format!("{rel}/{name}") };
            if self.skip.matches(&child) {
                continue;
            }
            if f.name.to_str().is_none() {
                (self.error)(&child, io::Error::other("Name ist kein gültiges Unicode, wird umbenannt gesichert"));
            }
            match self.one(abs.join(&f.name), child, &f) {
                Ok(true) => {}
                Ok(false) => return false,
                Err((rel, e)) => (self.error)(&rel, e),
            }
        }
        true
    }

    fn one(&mut self, p: PathBuf, rel: String, f: &Found) -> Result<bool, (String, io::Error)> {
        let has = |a| f.attributes & a != 0;
        if has(ENCRYPTED) && !has(DIRECTORY) {
            return Err((rel, io::Error::other("EFS-verschlüsselte Datei wird nicht gesichert")));
        }
        let follow = has(REPARSE) && !has(DIRECTORY) && FILTERED.contains(&f.tag);
        let place = Place::new(p, follow);
        let i = match place.info() {
            Ok(i) => i,
            Err(e) => return Err((rel, e)),
        };
        let mut n = Node { short: f.short.clone(), ..node(rel, &i) };
        if follow {
            n.mode &= !(REPARSE | SPARSE);
        }
        if has(DIRECTORY) {
            n.kind = Kind::Dir;
            let (rel, path) = (n.path.clone(), place.path.clone());
            // Hinter einer Verknüpfung liegt ein anderer Ordner
            return Ok((self.entry)(n, Some(place)) && (has(REPARSE) || self.dir(&path, &rel)));
        }
        if i.links > 1 {
            if let Some(first) = self.links.get(&i.id) {
                (n.kind, n.link) = (Kind::Hardlink, first.clone());
                return Ok((self.entry)(n, None));
            }
            self.links.insert(i.id, n.path.clone());
        }
        n.size = i.size as i64;
        Ok((self.entry)(n, Some(place)))
    }
}
