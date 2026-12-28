//! Stellt Ordner wieder her.

#[cfg_attr(windows, path = "restore/windows.rs")]
#[cfg_attr(unix, path = "restore/linux.rs")]
mod os;

pub use os::Target;

#[cfg(unix)]
pub mod ntfs;

use crate::upload::{Cancel, lock};
use anyhow::{Context, Result, anyhow, ensure};
use bastion_core::model::{ChunkReader, Id, Kind, Node, Volume, read_tree};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;
use std::thread;

const FETCHERS: usize = 8;
const AHEAD: usize = 48;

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

/// Ziel für ein ganzes Volume im Rettungssystem.
pub fn whole(root: &Path, os: &str, fs: &str) -> Result<Box<dyn Sink>> {
    #[cfg(unix)]
    if os == "windows" {
        return Ok(Box::new(ntfs::Ntfs::new(root, fs.eq_ignore_ascii_case("ntfs"))));
    }
    let _ = (os, fs);
    Ok(Box::new(Target::new(root, Rights::Full, Existing::Replace)?))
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

/// Nennt der Name genau einen Eintrag in einem Ordner? Unter Windows
/// stünde nach `:` ein weiterer Strom.
fn plain(name: &str) -> bool {
    let bad: &[char] = if cfg!(windows) { &['/', '\0', '\\', ':'] } else { &['/', '\0'] };
    !matches!(name, "" | "." | "..") && !name.contains(bad)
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

/// Ein Eintrag, der nicht geschrieben wurde, und warum.
pub type Failed = (String, anyhow::Error);

/// Wohin ein Volume geschrieben wird: ein Ordner oder die Platten einer VM.
pub trait Sink {
    /// `content` schreibt den Inhalt von `n`.
    fn write(&mut self, n: &Node, content: &mut dyn FnMut(&mut dyn Content) -> Result<()>) -> Result<()>;
    /// Ab jetzt kommen Nachzügler, für die der Baum schon vorbei ist.
    fn late(&mut self) {}
    fn finish(&mut self) {}
    /// Schließt das Laufwerk ab. Vorher ist nichts davon brauchbar.
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
    /// Was seit dem letzten Aufruf im Hintergrund schiefging.
    fn failed(&mut self) -> Vec<Failed> {
        vec![]
    }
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
            let mut part = Stats { files: st.files, bytes: st.bytes, ..Stats::default() };
            let mut shown = st.bytes;
            let res = t.write(&n, &mut |f| {
                if let Some(b) = &n.inline {
                    f.write_all(&b.0)?;
                }
                while let Some(b) = next()? {
                    cancel.pass(b.len())?;
                    f.write_all(&b)?;
                    part.bytes += b.len() as i64;
                    if part.bytes - shown > 64 << 20 {
                        shown = part.bytes;
                        progress(&part);
                    }
                }
                Ok(())
            });
            while !cancel.is_set() && !matches!(next(), Ok(None)) {}
            cancel.check()?;
            if let Err(e) = res {
                st.fail(&n.path, &e);
            }
            t.failed().iter().for_each(|(path, e)| st.fail(path, e));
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
    t.failed().iter().for_each(|(path, e)| st.fail(path, e));
    progress(&st);
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(std::fs::read(&p).unwrap() == want);
        std::fs::remove_file(&p).unwrap();
    }
}
