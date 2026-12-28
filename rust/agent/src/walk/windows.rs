//! Durchläuft ein Volume von Windows. Der Inhalt einer Datei ist der Strom
//! von `BackupRead` mit Rechten, Daten und weiteren Strömen. Auch Ordner und
//! Verknüpfungen haben einen.
//!
//! Windows braucht für die Angaben zu einer Datei fast eine Millisekunde. Acht
//! Threads holen sie im Voraus, `entry` bekommt trotzdem alles der Reihe nach.

use crate::exclude::Excludes;
use crate::system::attribute::{DIRECTORY, ENCRYPTED, REPARSE, SPARSE};
use crate::system::verbatim;
use bastion_core::model::{Kind, Node};
use bastion_windows::file::{self, AUDIT, BACKUP, BackupReader, CONTROL, EXISTING, Found, NO_FOLLOW, READ, SEQUENTIAL, SHARE_ALL};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::{io, thread};

/// Von Windows komprimierte und deduplizierte Dateien liest man durch den
/// Filter: So kommen sie als gewöhnliche Dateien zurück, die jedes Volume kennt.
const FILTERED: [u32; 2] = [0x8000_0017, 0x8000_0013];

const THREADS: usize = 8;
/// So viele Einträge eines Ordners fragt ein Thread am Stück ab.
const PART: usize = 64;
/// So viele Teile und so viele Einträge eines Ordners sind im Voraus unterwegs.
const PARTS: usize = 2 * THREADS;
const AHEAD: usize = 64;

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

/// Eintrag eines Ordners mit allem, was Windows dazu sagt.
struct Item {
    found: Found,
    rel: String,
    place: Place,
    follow: bool,
    info: io::Result<file::Info>,
}

impl Item {
    fn has(&self, a: u32) -> bool {
        self.found.attributes & a != 0
    }

    /// Hinter einer Verknüpfung liegt ein anderer Ordner.
    fn is_open_dir(&self) -> bool {
        self.has(DIRECTORY) && !self.has(REPARSE)
    }
}

enum Task {
    List(PathBuf, String, Sender<io::Result<Listing>>),
    Info(PathBuf, String, Vec<Found>, Sender<Vec<Item>>),
}

enum Listing {
    Small(Vec<Item>),
    /// Zu viele für einen Thread.
    Large(Vec<Found>),
}

fn items(skip: &Excludes, abs: &Path, rel: &str, all: Vec<Found>) -> Vec<Item> {
    let one = |found: Found| {
        let name = found.name.to_string_lossy();
        let rel = if rel.is_empty() { name.into_owned() } else { format!("{rel}/{name}") };
        if skip.matches(&rel) {
            return None;
        }
        let has = |a| found.attributes & a != 0;
        let follow = has(REPARSE) && !has(DIRECTORY) && FILTERED.contains(&found.tag);
        let place = Place::new(abs.join(&found.name), follow);
        let info = if has(ENCRYPTED) && !has(DIRECTORY) {
            Err(io::Error::other("EFS-verschlüsselte Datei wird nicht gesichert"))
        } else {
            place.info()
        };
        Some(Item { found, rel, place, follow, info })
    };
    all.into_iter().filter_map(one).collect()
}

fn list(skip: &Excludes, abs: &Path, rel: &str) -> io::Result<Listing> {
    let mut all = file::list(abs)?;
    all.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(if all.len() > PART { Listing::Large(all) } else { Listing::Small(items(skip, abs, rel, all)) })
}

struct Walk<F, E> {
    tasks: Sender<Task>,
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

pub fn walk<F, E>(_windows: bool, root: &Path, skip: &Excludes, mut entry: F, error: E) -> io::Result<()>
where
    F: FnMut(Node, Option<Place>) -> bool,
    E: FnMut(&str, io::Error),
{
    bastion_windows::system::enable_privileges();
    // Ohne Trennzeichen am Ende wäre es das Gerät statt der Wurzel
    let root = verbatim(root).join("");
    let place = Place::new(root.clone(), false);
    let n = Node { kind: Kind::Dir, ..node(String::new(), &place.info()?) };
    if !entry(n, Some(place)) {
        return Ok(());
    }
    let (tasks, todo) = unbounded::<Task>();
    thread::scope(|s| {
        for _ in 0..THREADS {
            let todo = todo.clone();
            s.spawn(move || {
                // Bricht der Durchlauf ab, holt niemand mehr etwas ab
                for t in todo {
                    match t {
                        Task::List(abs, rel, to) => _ = to.send(list(skip, &abs, &rel)),
                        Task::Info(abs, rel, all, to) => _ = to.send(items(skip, &abs, &rel, all)),
                    }
                }
            });
        }
        let mut w = Walk { tasks, entry, error, links: HashMap::new() };
        let all = w.fetch(&root, "");
        w.dir(&root, "", &all);
    });
    Ok(())
}

/// Die Einträge eines Ordners der Reihe nach.
struct Entries<'a> {
    abs: &'a Path,
    rel: &'a str,
    rest: VecDeque<Vec<Found>>,
    parts: VecDeque<Receiver<Vec<Item>>>,
    ready: VecDeque<Item>,
}

impl Entries<'_> {
    fn next(&mut self, tasks: &Sender<Task>) -> Option<Item> {
        while self.ready.is_empty() {
            while self.parts.len() < PARTS
                && let Some(all) = self.rest.pop_front()
            {
                let (to, part) = bounded(1);
                tasks.send(Task::Info(self.abs.into(), self.rel.into(), all, to)).ok()?;
                self.parts.push_back(part);
            }
            self.ready = self.parts.pop_front()?.recv().ok()?.into();
        }
        self.ready.pop_front()
    }
}

type Fetched = Receiver<io::Result<Listing>>;

impl<F, E> Walk<F, E>
where
    F: FnMut(Node, Option<Place>) -> bool,
    E: FnMut(&str, io::Error),
{
    fn fetch(&self, abs: &Path, rel: &str) -> Fetched {
        let (to, all) = bounded(1);
        let _ = self.tasks.send(Task::List(abs.into(), rel.into(), to));
        all
    }

    fn dir(&mut self, abs: &Path, rel: &str, all: &Fetched) -> bool {
        let all = all.recv().unwrap_or_else(|_| Err(io::Error::other("Durchlauf abgestürzt")));
        let mut e = Entries { abs, rel, rest: VecDeque::new(), parts: VecDeque::new(), ready: VecDeque::new() };
        match all {
            Ok(Listing::Small(l)) => e.ready = l.into(),
            Ok(Listing::Large(l)) => {
                let mut l = l.into_iter().peekable();
                while l.peek().is_some() {
                    e.rest.push_back(l.by_ref().take(PART).collect());
                }
            }
            Err(e) => {
                (self.error)(rel, e);
                return true;
            }
        }
        let mut ahead: VecDeque<(Item, Option<Fetched>)> = VecDeque::new();
        loop {
            while ahead.len() < AHEAD
                && let Some(i) = e.next(&self.tasks)
            {
                let inner = (i.is_open_dir() && i.info.is_ok()).then(|| self.fetch(&i.place.path, &i.rel));
                ahead.push_back((i, inner));
            }
            let Some((i, inner)) = ahead.pop_front() else { return true };
            if i.found.name.to_str().is_none() {
                (self.error)(&i.rel, io::Error::other("Name ist kein gültiges Unicode, wird umbenannt gesichert"));
            }
            if !self.one(i, inner.as_ref()) {
                return false;
            }
        }
    }

    fn one(&mut self, item: Item, inner: Option<&Fetched>) -> bool {
        let is_dir = item.has(DIRECTORY);
        let Item { found, rel, place, follow, info } = item;
        let i = match info {
            Ok(i) => i,
            Err(e) => {
                (self.error)(&rel, e);
                return true;
            }
        };
        let mut n = Node { short: found.short, ..node(rel, &i) };
        if follow {
            n.mode &= !(REPARSE | SPARSE);
        }
        if is_dir {
            n.kind = Kind::Dir;
            let (rel, path) = (n.path.clone(), place.path.clone());
            return (self.entry)(n, Some(place)) && inner.is_none_or(|all| self.dir(&path, &rel, all));
        }
        if i.links > 1 {
            if let Some(first) = self.links.get(&i.id) {
                (n.kind, n.link) = (Kind::Hardlink, first.clone());
                return (self.entry)(n, None);
            }
            self.links.insert(i.id, n.path.clone());
        }
        n.size = i.size as i64;
        (self.entry)(n, Some(place))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn in_order() {
        let root = std::env::temp_dir().join(format!("bastion-walk-{}", std::process::id()));
        let mut want = vec![String::new()];
        // Mehr Einträge und Ordner, als im Voraus unterwegs sind
        for d in 0..150 {
            want.push(format!("o{d:03}"));
            for u in 0..3 {
                want.push(format!("o{d:03}/u{u}"));
                fs::create_dir_all(root.join(want.last().unwrap())).unwrap();
                want.extend((0..d % 5).map(|f| format!("o{d:03}/u{u}/{f}")));
            }
        }
        want.push("viele".into());
        fs::create_dir(root.join("viele")).unwrap();
        want.extend((0..2000).map(|f| format!("viele/{f:04}")));
        for w in want.iter().filter(|w| w.rsplit('/').next().is_some_and(|n| n.parse::<u32>().is_ok())) {
            fs::write(root.join(w), w).unwrap();
        }
        fs::hard_link(root.join("viele/0007"), root.join("viele/zweiter")).unwrap();
        fs::write(root.join("viele/weg.tmp"), "").unwrap();
        want.push("viele/zweiter".into());
        let mut skip = Excludes::new(true);
        skip.add("", "viele/*.tmp");
        let (mut got, mut link) = (vec![], String::new());
        let entry = |n: Node, _: Option<Place>| {
            if n.kind == Kind::Hardlink {
                link = n.link;
            }
            got.push(n.path);
            true
        };
        walk(true, &root, &skip, entry, |p, e| panic!("{p}: {e}")).unwrap();
        assert_eq!((got, &*link), (want, "viele/0007"));
        let mut n = 0;
        let stop = |_: Node, _: Option<Place>| {
            n += 1;
            n < 500
        };
        walk(true, &root, &skip, stop, |_, _| ()).unwrap();
        assert_eq!(n, 500, "Abbruch hält sofort an");
        fs::remove_dir_all(root).unwrap();
    }
}
