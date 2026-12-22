//! In Sicherungen blättern, suchen und Dateien herunterladen.
//!
//! Zum Blättern gibt es je Sicherung ein Verzeichnis mit Namen, Größen und
//! Zeiten in `cache/<id>.idx`. Es entsteht nach jeder Sicherung, damit auch
//! große Abbilder sofort aufgehen. Inhalte kommen immer aus dem Speicherort.

use crate::auth::User;
use crate::http::{App, Code, Reply, Req, attachment, download, fail, json};
use crate::state::{Server, lock};
use anyhow::{Context, Result, ensure};
use bastion_core::model::{ChunkReader, Id, Kind, Node, Volume, read_tree};
use bastion_core::store::Store;
use bastion_core::winstream;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufReader, Cursor, Read, Write};
use std::sync::{Arc, Mutex};
use zip::write::SimpleFileOptions;

const NONE: u32 = u32::MAX;
const MAGIC: &[u8; 8] = b"BASIDX1\n";
/// So viele Verzeichnisse bleiben im Speicher.
const OPEN: usize = 4;

struct Entry {
    /// Stelle des Namens in `Tree::names`.
    name: (u32, u32),
    kind: Kind,
    size: i64,
    mtime: i64,
    parent: u32,
}

#[derive(Default)]
struct Tree {
    names: String,
    /// In der Reihenfolge der Sicherung, die Wurzel steht vorn.
    entries: Vec<Entry>,
    /// Ordner mit ihrem Inhalt: zuerst Ordner, dann nach Namen.
    children: HashMap<u32, Vec<u32>>,
}

type Index = Vec<(String, Tree)>;

#[derive(Default)]
pub struct Indexes {
    open: Mutex<VecDeque<(String, Arc<Index>)>>,
    /// Wird gerade erstellt. Wer es auch braucht, wartet darauf.
    building: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::File => "f",
        Kind::Dir => "d",
        Kind::Symlink => "l",
        Kind::Hardlink => "h",
        Kind::Char => "c",
        Kind::Block => "b",
        Kind::Fifo => "p",
        Kind::Socket => "s",
    }
}

const KINDS: [Kind; 8] = [Kind::File, Kind::Dir, Kind::Symlink, Kind::Hardlink, Kind::Char, Kind::Block, Kind::Fifo, Kind::Socket];

impl Tree {
    fn push(&mut self, name: &str, kind: Kind, size: i64, mtime: i64, parent: u32) -> Result<()> {
        let at = u32::try_from(self.names.len()).context("zu viele Namen")?;
        self.names.push_str(name);
        self.entries.push(Entry { name: (at, name.len() as u32), kind, size, mtime, parent });
        Ok(())
    }

    fn name(&self, i: u32) -> &str {
        let (at, n) = self.entries[i as usize].name;
        &self.names[at as usize..(at + n) as usize]
    }

    /// Ordnet den Inhalt der Ordner, wenn alle Einträge da sind.
    fn sort(&mut self) {
        let mut all: HashMap<u32, Vec<u32>> = HashMap::new();
        for (i, e) in self.entries.iter().enumerate().filter(|(_, e)| e.parent != NONE) {
            all.entry(e.parent).or_default().push(i as u32);
        }
        for list in all.values_mut() {
            list.sort_by_cached_key(|i| (self.entries[*i as usize].kind != Kind::Dir, self.name(*i).to_lowercase()));
        }
        self.children = all;
    }

    fn list(&self, dir: u32) -> &[u32] {
        self.children.get(&dir).map_or(&[], |l| l)
    }

    fn find(&self, path: &str) -> Option<u32> {
        (!self.entries.is_empty()).then_some(())?;
        path.split('/').filter(|p| !p.is_empty()).try_fold(0, |dir, p| self.list(dir).iter().copied().find(|i| self.name(*i) == p))
    }

    fn path(&self, mut i: u32) -> String {
        let mut parts = vec![];
        while i != 0 && i != NONE {
            parts.push(self.name(i));
            i = self.entries[i as usize].parent;
        }
        parts.reverse();
        parts.join("/")
    }

    fn json(&self, i: u32) -> Value {
        let e = &self.entries[i as usize];
        let mut v = json!({"name": self.name(i), "path": self.path(i), "type": kind_name(e.kind), "size": e.size, "mtime": e.mtime});
        if !self.list(i).is_empty() {
            v["items"] = json!(self.list(i).len());
        }
        v
    }

    fn read(v: &Volume, store: &Store) -> Result<Self> {
        let (mut t, mut dirs) = (Self::default(), HashMap::new());
        read_tree(ChunkReader::new(&v.tree, |id| store.get(id)), |n| {
            let i = t.entries.len() as u32;
            ensure!(i < NONE, "zu viele Dateien");
            let (dir, name) = n.split();
            let parent = if n.path.is_empty() { NONE } else { dirs.get(dir).copied().unwrap_or(NONE) };
            t.push(name, n.kind, n.size, n.mtime.div_euclid(1_000_000_000), parent)?;
            if n.kind == Kind::Dir {
                dirs.insert(n.path, i);
            }
            Ok(())
        })?;
        t.sort();
        Ok(t)
    }

    fn encode(&self, out: &mut impl Write) -> std::io::Result<()> {
        out.write_all(&(self.names.len() as u64).to_le_bytes())?;
        out.write_all(self.names.as_bytes())?;
        out.write_all(&(self.entries.len() as u64).to_le_bytes())?;
        for e in &self.entries {
            out.write_all(&e.name.1.to_le_bytes())?;
            out.write_all(&e.parent.to_le_bytes())?;
            out.write_all(&e.size.to_le_bytes())?;
            out.write_all(&e.mtime.to_le_bytes())?;
            out.write_all(&[KINDS.iter().position(|k| *k == e.kind).unwrap_or(0) as u8])?;
        }
        Ok(())
    }

    fn decode(r: &mut impl Read) -> Result<Self> {
        let mut t = Self { names: text(r)?, ..Self::default() };
        let (n, mut at) = (u64::from_le_bytes(bytes(r)?), 0u32);
        for i in 0..n {
            let len = u32::from_le_bytes(bytes(r)?);
            let parent = u32::from_le_bytes(bytes(r)?);
            let (size, mtime) = (i64::from_le_bytes(bytes(r)?), i64::from_le_bytes(bytes(r)?));
            let kind = *KINDS.get(usize::from(bytes::<1>(r)?[0])).context("Art unbekannt")?;
            let end = at.checked_add(len).context("Länge")?;
            // Ein Ordner steht immer vor seinem Inhalt
            ensure!(t.names.get(at as usize..end as usize).is_some() && (parent == NONE || u64::from(parent) < i), "beschädigt");
            t.entries.push(Entry { name: (at, len), kind, size, mtime, parent });
            at = end;
        }
        t.sort();
        Ok(t)
    }
}

fn bytes<const N: usize>(r: &mut impl Read) -> std::io::Result<[u8; N]> {
    let mut b = [0; N];
    r.read_exact(&mut b).map(|()| b)
}

fn text(r: &mut impl Read) -> Result<String> {
    let (n, mut s) = (u64::from_le_bytes(bytes(r)?), String::new());
    ensure!(r.take(n).read_to_string(&mut s)? as u64 == n, "abgeschnitten");
    Ok(s)
}

fn encode(index: &Index) -> Result<Vec<u8>> {
    let mut out = MAGIC.to_vec();
    let mut z = zstd::Encoder::new(&mut out, 1)?;
    z.write_all(&(index.len() as u64).to_le_bytes())?;
    for (key, tree) in index {
        z.write_all(&(key.len() as u64).to_le_bytes())?;
        z.write_all(key.as_bytes())?;
        tree.encode(&mut z)?;
    }
    z.finish()?;
    Ok(out)
}

fn decode(b: &[u8]) -> Result<Index> {
    let mut r = BufReader::new(zstd::Decoder::new(b.strip_prefix(MAGIC).context("anderes Format")?)?);
    (0..u64::from_le_bytes(bytes(&mut r)?)).map(|_| Ok((text(&mut r)?, Tree::decode(&mut r)?))).collect()
}

impl Server {
    fn index(&self, id: &str) -> Result<Arc<Index>> {
        let cached = || lock(&self.indexes.open).iter().find(|x| x.0 == id).map(|x| x.1.clone());
        if let Some(i) = cached() {
            return Ok(i);
        }
        let one = lock(&self.indexes.building).entry(id.to_owned()).or_default().clone();
        let guard = lock(&one);
        let r = cached().map_or_else(|| self.load_index(id), Ok);
        drop(guard);
        lock(&self.indexes.building).remove(id);
        r
    }

    fn load_index(&self, id: &str) -> Result<Arc<Index>> {
        let snap = self.snapshot(id)?.context("Backup nicht gefunden")?;
        let file = self.path(&["cache", &format!("{}.idx", snap.id)]);
        let known = std::fs::read(&file).ok().and_then(|b| decode(&b).ok());
        let index = Arc::new(match known {
            Some(i) => i,
            None => {
                let store = self.store(self.snapshot_storage(id)?)?;
                let one = |v: &Volume| Ok((v.key.clone(), Tree::read(v, &store).with_context(|| v.key.clone())?));
                let index = snap.volumes.iter().map(one).collect::<Result<Index>>()?;
                // Ohne die Datei dauert nur das nächste Öffnen länger
                if let Err(e) = encode(&index).and_then(|b| bastion_core::store::write_durable(&file, &b)) {
                    eprintln!("Verzeichnis von {id} nicht gespeichert: {e:#}");
                }
                index
            }
        });
        let mut open = lock(&self.indexes.open);
        open.push_back((id.to_owned(), index.clone()));
        while open.len() > OPEN {
            open.pop_front();
        }
        Ok(index)
    }

    /// Erstellt nach dem Start, was noch fehlt.
    pub fn index_missing(&self) -> Result<()> {
        for id in self.db.column::<String>("SELECT id FROM snapshots WHERE deleted=0 ORDER BY time DESC", [])? {
            if self.stopping() {
                break;
            }
            if !self.path(&["cache", &format!("{id}.idx")]).exists() {
                self.build_index(&id);
            }
        }
        Ok(())
    }

    pub fn build_index(&self, id: &str) {
        if let Err(e) = self.index(id) {
            eprintln!("Verzeichnis von {id}: {e:#}");
        }
    }
}

fn with_tree(s: &Server, r: &Req, f: impl FnOnce(&Tree) -> Reply) -> Reply {
    let index = s.index(r.param("id")).code(400)?;
    match index.iter().find(|v| v.0 == r.query("vol")) {
        Some(v) => f(&v.1),
        None => fail(400, "Volume nicht im Backup"),
    }
}

/// Inhalt eines Ordners, seitenweise.
pub fn list(s: &App, r: &Req, _: &User) -> Reply {
    with_tree(s, r, |t| {
        let Some(dir) = t.find(r.query("path")) else { return fail(404, "Ordner nicht gefunden") };
        let offset: usize = r.query("offset").parse().unwrap_or(0);
        let limit = r.query("limit").parse().ok().filter(|n| (1..=2000).contains(n)).unwrap_or(500);
        let all = t.list(dir);
        let entries: Vec<_> = all.iter().skip(offset).take(limit).map(|i| t.json(*i)).collect();
        json(&json!({"entries": entries, "total": all.len(), "offset": offset}))
    })
}

/// `*` steht für beliebig viele Zeichen, `?` für eines.
fn matches(pattern: &[char], name: &[char]) -> bool {
    let (mut p, mut n, mut star) = (0, 0, None);
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(c) if *c == '?' || *c == name[n] => (p, n) = (p + 1, n + 1),
            _ => match &mut star {
                // Der letzte Stern übernimmt ein Zeichen mehr
                Some((at, from)) => {
                    *from += 1;
                    (p, n) = (*at + 1, *from);
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

pub fn search(s: &App, r: &Req, _: &User) -> Reply {
    let q = r.query("q").trim().to_lowercase();
    if q.chars().count() < 2 {
        return fail(400, "Mindestens 2 Zeichen eingeben");
    }
    let pattern: Option<Vec<char>> = q.contains(['*', '?']).then(|| q.chars().collect());
    with_tree(s, r, |t| {
        let hit = |i: &u32| {
            let name = t.name(*i).to_lowercase();
            pattern.as_ref().map_or_else(|| name.contains(&q), |p| matches(p, &name.chars().collect::<Vec<_>>()))
        };
        let (mut entries, mut total) = (vec![], 0);
        for i in (1..t.entries.len() as u32).filter(hit) {
            total += 1;
            if entries.len() < 500 {
                entries.push(t.json(i));
            }
        }
        json(&json!({"entries": entries, "total": total}))
    })
}

// ---------- Herunterladen ----------

/// Die Dateien einer Auswahl, mit dem Ziel jedes Hardlinks.
struct Source {
    store: Arc<Store>,
    volume: Volume,
    path: String,
    links: HashMap<String, Node>,
}

impl Source {
    fn within(&self, path: &str) -> bool {
        self.path.is_empty() || path.strip_prefix(&self.path).is_some_and(|r| r.is_empty() || r.starts_with('/'))
    }

    fn nodes(&self, f: impl FnMut(Node) -> Result<()>) -> Result<()> {
        read_tree(ChunkReader::new(&self.volume.tree, |id| self.store.get(id)), f)
    }

    /// Liest den Baum bis zu zweimal und liefert den gewählten Eintrag.
    fn prepare(&mut self) -> Result<Option<Node>> {
        let (mut first, mut links) = (None, HashSet::new());
        self.nodes(|n| {
            if self.within(&n.path) {
                if n.kind == Kind::Hardlink {
                    links.insert(n.link.clone());
                }
                first.get_or_insert(n);
            }
            Ok(())
        })?;
        if !links.is_empty() {
            let mut found = HashMap::new();
            self.nodes(|n| {
                if n.kind == Kind::File && links.contains(&n.path) {
                    found.insert(n.path.clone(), n);
                }
                Ok(())
            })?;
            self.links = found;
        }
        Ok(first)
    }

    fn target<'a>(&'a self, n: &'a Node) -> Result<&'a Node> {
        if n.kind == Kind::Hardlink { self.links.get(&n.link).with_context(|| format!("{}: {} fehlt", n.path, n.link)) } else { Ok(n) }
    }

    fn reader<'a>(&'a self, n: &'a Node) -> Box<dyn Read + 'a> {
        match &n.inline {
            Some(b) => Box::new(Cursor::new(&b.0)),
            None => Box::new(ChunkReader::new(&n.chunks, |id: &Id| self.store.get(id))),
        }
    }

    fn size(&self, n: &Node) -> Result<Option<u64>> {
        if self.volume.win_stream { winstream::size(&mut self.reader(n)) } else { Ok(Some(n.stream_size as u64)) }
    }

    fn write(&self, n: &Node, w: &mut impl Write) -> Result<()> {
        let mut r = self.reader(n);
        if self.volume.win_stream {
            winstream::extract(&mut r, w, n.size.max(0) as u64)
        } else {
            std::io::copy(&mut r, w)?;
            Ok(())
        }
    }

    fn zip(&self, folder: &str, w: &mut dyn Write) -> Result<()> {
        let mut z = zip::ZipWriter::new_stream(w);
        self.nodes(|n| {
            if ![Kind::File, Kind::Hardlink].contains(&n.kind) || !self.within(&n.path) {
                return Ok(());
            }
            let inside = n.path[self.path.len()..].trim_start_matches('/');
            // würde beim Entpacken außerhalb des Zielordners landen
            if inside.split(['/', '\\']).any(|p| p == ".." || p.is_empty()) {
                return Ok(());
            }
            let node = self.target(&n)?;
            let name = if self.path.is_empty() { inside.to_owned() } else { format!("{folder}/{inside}") };
            let time = jiff::Timestamp::from_nanosecond(node.mtime.into()).unwrap_or_default();
            let t = time.to_zoned_datetime(jiff::tz::TimeZone::system());
            let part = |n: i8| n.unsigned_abs();
            let year = u16::try_from(t.year()).unwrap_or(0);
            let time =
                zip::DateTime::from_date_and_time(year, part(t.month()), part(t.day()), part(t.hour()), part(t.minute()), part(t.second()));
            // Bei sehr großen Dateien stehen die Längen in einem größeren Feld
            let large = node.size.max(node.stream_size) >= 0xf000_0000;
            z.start_file(name, SimpleFileOptions::default().last_modified_time(time.unwrap_or_default()).large_file(large))?;
            self.write(node, &mut z).with_context(|| n.path.clone())
        })?;
        z.finish()?;
        Ok(())
    }
}

pub fn fetch(s: &App, r: &Req, u: &User) -> Reply {
    let Some(snap) = s.snapshot(r.param("id"))? else { return fail(404, "Backup nicht gefunden") };
    let store = s.store(s.snapshot_storage(&snap.id)?).code(503)?;
    let path = r.query("path").trim_matches('/').to_owned();
    let Some(volume) = snap.volumes.into_iter().find(|v| v.key == r.query("vol")) else { return fail(400, "Volume nicht im Backup") };
    let detail = format!("{} {} {path}", snap.id, volume.key);
    let mut source = Source { store, volume, path, links: HashMap::new() };
    let Some(first) = source.prepare()? else { return fail(404, "nicht gefunden") };
    s.db.audit(&u.name, "download", &detail);
    let name = Some(first.split().1).filter(|n| !n.is_empty()).unwrap_or("volume").to_owned();
    if first.kind == Kind::Dir {
        let mut r = download(&format!("{name}.zip"), None, format!("Herunterladen von {detail}"), move |w| source.zip(&name, w))?;
        r.headers_mut().insert("content-type", axum::http::HeaderValue::from_static("application/zip"));
        return Ok(r);
    }
    if ![Kind::File, Kind::Hardlink].contains(&first.kind) {
        return fail(400, "Nur Dateien und Ordner lassen sich herunterladen");
    }
    let size = source.size(source.target(&first)?)?;
    download(&name, size, format!("Herunterladen von {detail}"), move |mut w| source.write(source.target(&first)?, &mut w))
}

/// Eine fertige Datei als Antwort.
pub fn send(name: &str, data: Vec<u8>) -> Reply {
    let mut r = axum::response::Response::new(data.into());
    attachment(&mut r, name)?;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        let m = |p: &str, n: &str| matches(&p.chars().collect::<Vec<_>>(), &n.chars().collect::<Vec<_>>());
        for (p, n) in [("*.txt", "a.txt"), ("a*b*c", "axxbyybzzc"), ("??.log", "ab.log"), ("*", ""), ("bü?o*", "büro.doc")] {
            assert!(m(p, n), "{p} {n}");
        }
        for (p, n) in [("*.txt", "a.txt.bak"), ("?", ""), ("a*b", "ac"), ("??", "abc")] {
            assert!(!m(p, n), "{p} {n}");
        }
    }

    #[test]
    fn tree_survives_the_file() {
        let mut t = Tree::default();
        for (name, kind, parent) in
            [("", Kind::Dir, NONE), ("b.txt", Kind::File, 0), ("Zoo", Kind::Dir, 0), ("Ärger", Kind::File, 2), ("A.txt", Kind::File, 0)]
        {
            t.push(name, kind, 5, -1, parent).unwrap();
        }
        t.sort();
        let file = encode(&vec![("C:".into(), t)]).unwrap();
        let index = decode(&file).unwrap();
        let t = &index[0].1;
        let names: Vec<_> = t.list(0).iter().map(|i| t.name(*i)).collect();
        assert_eq!((&*index[0].0, names), ("C:", vec!["Zoo", "A.txt", "b.txt"]));
        assert_eq!(t.path(t.find("/Zoo/Ärger/").unwrap()), "Zoo/Ärger");
        assert!(t.find("Zoo/nix").is_none() && decode(&file[..file.len() - 4]).is_err() && decode(b"gob").is_err());
        assert_eq!(t.json(2)["items"], 1);
    }
}
