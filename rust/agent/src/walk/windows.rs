//! Durchläuft ein Volume von Windows. Der Inhalt einer Datei ist der Strom
//! von `BackupRead` mit Rechten, Daten und weiteren Strömen. Auch Ordner und
//! Verknüpfungen haben einen.
//!
//! Aus einem Snapshot liest [`Raw`] Angaben und Inhalt selbst. Windows braucht
//! allein für die Angaben zu einer Datei fast eine Millisekunde. Acht Threads
//! holen sie im Voraus, `entry` bekommt trotzdem alles der Reihe nach.

use super::raw::Raw;
use crate::exclude::Excludes;
use crate::system::attribute::{DIRECTORY, ENCRYPTED, REPARSE, SPARSE};
use crate::system::verbatim;
use bastion_core::model::{Kind, Node};
use bastion_windows::file::{self, AUDIT, BACKUP, BackupReader, CONTROL, EXISTING, Found, NO_FOLLOW, READ, SEQUENTIAL, SHARE_ALL};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
    /// Damit geht es ohne Windows.
    raw: Option<(Arc<Raw>, u64)>,
}

impl Place {
    fn new(path: PathBuf, follow: bool) -> Self {
        Self { path, flags: BACKUP | if follow { 0 } else { NO_FOLLOW }, raw: None }
    }

    pub fn open(&self) -> io::Result<Box<dyn io::Read>> {
        if let Some((raw, id)) = &self.raw
            && let Ok(r) = raw.read(*id)
        {
            return Ok(r);
        }
        let with = |access| file::open(&self.path, access, SHARE_ALL, EXISTING, self.flags | SEQUENTIAL);
        // Ohne das Recht dafür bleibt die Überwachungsliste weg
        with(READ | CONTROL | AUDIT).or_else(|_| with(READ | CONTROL)).map(|f| Box::new(BackupReader::new(f)) as _)
    }

    /// Nach einem Fehler: Gibt es noch einen Weg zum Inhalt?
    pub fn other_way(&mut self) -> bool {
        self.raw.take().is_some()
    }

    fn info(&self) -> io::Result<file::Info> {
        if let Some((raw, id)) = &self.raw
            && let Ok(i) = raw.info(*id)
        {
            return Ok(i);
        }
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

fn items(raw: Option<&Arc<Raw>>, skip: &Excludes, abs: &Path, rel: &str, all: Vec<Found>) -> Vec<Item> {
    let one = |found: Found| {
        let name = found.name.to_string_lossy();
        let rel = if rel.is_empty() { name.into_owned() } else { format!("{rel}/{name}") };
        if skip.matches(&rel) {
            return None;
        }
        let has = |a| found.attributes & a != 0;
        let follow = has(REPARSE) && !has(DIRECTORY) && FILTERED.contains(&found.tag);
        let mut place = Place::new(abs.join(&found.name), follow);
        place.raw = raw.filter(|_| found.id != 0).map(|r| (r.clone(), found.id));
        let info = if has(ENCRYPTED) && !has(DIRECTORY) {
            Err(io::Error::other("EFS-verschlüsselte Datei wird nicht gesichert"))
        } else {
            place.info()
        };
        Some(Item { found, rel, place, follow, info })
    };
    all.into_iter().filter_map(one).collect()
}

fn list(raw: Option<&Arc<Raw>>, skip: &Excludes, abs: &Path, rel: &str) -> io::Result<Listing> {
    let ids = raw.and_then(|_| file::list_ids(abs).ok());
    let mut all = ids.map_or_else(|| file::list(abs), Ok)?;
    all.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(if all.len() > PART { Listing::Large(all) } else { Listing::Small(items(raw, skip, abs, rel, all)) })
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

/// Liefert, warum es nur mit Windows ging.
pub fn walk<F, E>(_windows: bool, root: &Path, skip: &Excludes, mut entry: F, error: E) -> io::Result<Option<String>>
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
        return Ok(None);
    }
    let (raw, why) = match Raw::of(&root) {
        Some(Ok(r)) => (Some(Arc::new(r)), None),
        Some(Err(e)) => (None, Some(e.to_string())),
        None => (None, None),
    };
    let raw = raw.as_ref();
    let (tasks, todo) = unbounded::<Task>();
    thread::scope(|s| {
        for _ in 0..THREADS {
            let todo = todo.clone();
            s.spawn(move || {
                // Bricht der Durchlauf ab, holt niemand mehr etwas ab
                for t in todo {
                    match t {
                        Task::List(abs, rel, to) => _ = to.send(list(raw, skip, &abs, &rel)),
                        Task::Info(abs, rel, all, to) => _ = to.send(items(raw, skip, &abs, &rel, all)),
                    }
                }
            });
        }
        let mut w = Walk { tasks, entry, error, links: HashMap::new() };
        let all = w.fetch(&root, "");
        w.dir(&root, "", &all);
    });
    Ok(why)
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
    use std::io::Read;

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

    /// Vergleicht jede Datei eines Snapshots mit dem, was Windows dazu sagt.
    /// `BASTION_SNAPSHOT=\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy1\Users`
    #[test]
    #[ignore = "braucht einen Snapshot"]
    fn same_as_windows() {
        let root = std::env::var("BASTION_SNAPSHOT").unwrap();
        let (tx, rx) = bounded::<(Node, Place)>(1000);
        let read = |r: io::Result<Box<dyn io::Read>>| -> Result<Vec<u8>, String> {
            let (mut b, mut h) = (vec![], vec![]);
            let mut r = r.map_err(|e| e.to_string())?;
            loop {
                let n = (&mut r).take(64 << 20).read_to_end(&mut b).map_err(|e| e.to_string())?;
                if n == 0 {
                    return Ok(h);
                }
                if n < 4096 && h.is_empty() {
                    h.append(&mut b);
                } else {
                    h.extend(bastion_core::model::Id::of(&b).0);
                    b.clear();
                }
            }
        };
        let sum = std::sync::Mutex::new((0, 0, [0.0; 4], HashMap::<String, (usize, String)>::new()));
        thread::scope(|s| {
            for _ in 0..THREADS {
                let (rx, sum) = (rx.clone(), &sum);
                s.spawn(move || {
                    for (n, mut p) in rx {
                        let Some((raw, id)) = p.raw.clone() else { continue };
                        let mut took = [0.0; 4];
                        let mut time = |i: usize, t: std::time::Instant| took[i] = t.elapsed().as_secs_f64();
                        let t = std::time::Instant::now();
                        let i = raw.info(id);
                        time(0, t);
                        let t = std::time::Instant::now();
                        let r = read(raw.read(id).map(|r| r as _));
                        time(1, t);
                        p.other_way();
                        let t = std::time::Instant::now();
                        // Die Größe eines Ordners steht nicht im Backup
                        let i2 = p.info().map(|i| file::Info { size: if n.kind == Kind::Dir { 0 } else { i.size }, ..i });
                        time(2, t);
                        let t = std::time::Instant::now();
                        let r2 = read(p.open());
                        time(3, t);
                        let mut what = vec![];
                        match (&i, &i2) {
                            (Ok(a), Ok(b)) if format!("{a:?}") != format!("{b:?}") => what.push(format!("Angaben|{a:?} statt {b:?}")),
                            (Err(e), _) => what.push(format!("Angaben nur über Windows|{e}")),
                            _ => (),
                        }
                        match (&r, &r2) {
                            (Ok(a), Ok(b)) if a != b => what.push(format!(
                                "Inhalt|{} statt {} Byte {:?} statt {:?}",
                                a.len(),
                                b.len(),
                                &a[..a.len().min(400)],
                                &b[..b.len().min(400)]
                            )),
                            (Err(e), _) => what.push(format!("Inhalt nur über Windows: {e}|{:?}", r2.as_ref().map(Vec::len))),
                            (Ok(_), Err(e)) => what.push(format!("Windows kann es nicht: {e}|")),
                            _ => (),
                        }
                        let mut s = sum.lock().unwrap();
                        s.0 += 1;
                        s.1 += n.size;
                        (0..4).for_each(|i| s.2[i] += took[i]);
                        for w in what {
                            let (k, more) = w.split_once('|').unwrap();
                            let e = s.3.entry(k.into()).or_insert_with(|| (0, format!("{} {:x}: {more}", n.path, n.mode)));
                            e.0 += 1;
                        }
                    }
                });
            }
            drop(rx);
            let skip = Excludes::new(true);
            let hint =
                walk(true, Path::new(&root), &skip, |n, p| p.is_none_or(|p| tx.send((n, p)).is_ok()), |p, e| println!("FEHLER {p}: {e}"));
            println!("{hint:?}");
            drop(tx);
        });
        let (n, bytes, took, bad) = sum.into_inner().unwrap();
        println!(
            "{n} Einträge, {bytes} Byte. Sekunden aller Threads: Angaben {:.1}, Inhalt {:.1}, über Windows {:.1} und {:.1}",
            took[0], took[1], took[2], took[3]
        );
        for (k, (n, first)) in bad {
            println!("{n} × {k}: {first}");
        }
    }
}
