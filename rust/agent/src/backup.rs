//! Sichert Ordner in eine Exportdatei.
//!
//! Aufbau wie im Go-Agent: Ein Thread geht durch die Ordner, acht lesen
//! Dateien und zerlegen sie, vier verdichten und verschlüsseln. Der Baum
//! entsteht in der Reihenfolge des Durchlaufs.

use crate::walk::Walk;
use anyhow::{Context, Result, bail, ensure};
use bastion_core::bundle::{Packer, Writer};
use bastion_core::chunker::{self, Chunker};
use bastion_core::model::{Blob, Id, Info, Kind, Node, Snapshot, Volume, Zone};
use crossbeam_channel::{Receiver, Sender, bounded};
use rustix::fs::{Mode, OFlags};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::thread;

const READERS: usize = 8;
const PACKERS: usize = 4;
const INLINE: usize = 4096;

/// Nimmt Blöcke an und schreibt sie im Hintergrund.
struct Sink<'a> {
    w: &'a Writer,
    queue: Sender<(Id, Vec<u8>)>,
    failed: &'a AtomicBool,
}

impl Sink<'_> {
    fn add(&self, b: &[u8]) -> Result<Id> {
        ensure!(!self.failed.load(Relaxed), "abgebrochen");
        let id = Id::of(b);
        if self.w.claim(id) {
            self.queue.send((id, b.to_vec())).ok().context("abgebrochen")?;
        }
        Ok(id)
    }
}

/// Der Verzeichnisbaum als JSON-Zeilen, zerlegt wie eine Datei.
struct Tree {
    buf: Vec<u8>,
    ids: Vec<Id>,
}

impl Tree {
    fn write(&mut self, n: &Node, to: &Sink) -> Result<()> {
        serde_json::to_writer(&mut self.buf, n)?;
        self.buf.push(b'\n');
        if self.buf.len() >= 2 * chunker::MAX { self.cut(to, chunker::MAX) } else { Ok(()) }
    }

    fn cut(&mut self, to: &Sink, keep: usize) -> Result<()> {
        let mut at = 0;
        while self.buf.len() - at > keep {
            let n = chunker::cut(&self.buf[at..]);
            self.ids.push(to.add(&self.buf[at..at + n])?);
            at += n;
        }
        self.buf.drain(..at);
        Ok(())
    }
}

type Read1 = (Node, Result<()>);

struct Job {
    node: Node,
    path: PathBuf,
    done: Sender<Read1>,
}

enum Ordered {
    Ready(Node),
    Wait(Receiver<Read1>),
}

fn content(n: &mut Node, path: &Path, ch: &mut Chunker, to: &Sink) -> Result<()> {
    // NONBLOCK: Wird die Datei gerade durch eine Pipe ersetzt, nicht warten.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NOATIME | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut f = File::from(rustix::fs::open(path, flags, Mode::empty()).map_err(io::Error::from)?);
    let mut head = Vec::with_capacity(INLINE + 1);
    (&mut f).take(INLINE as u64 + 1).read_to_end(&mut head)?;
    if head.len() <= INLINE {
        n.stream_size = head.len() as i64;
        n.inline = (!head.is_empty()).then_some(Blob(head));
        return Ok(());
    }
    ch.reset(&head);
    while let Some(b) = ch.next(&mut f)? {
        n.chunks.push(to.add(b)?);
        n.stream_size += b.len() as i64;
    }
    Ok(())
}

fn volume(root: &Path, skip: &Path, to: &Sink) -> Result<Volume> {
    let key = root.to_string_lossy().into_owned();
    let mut vol = Volume { key: key.clone(), root: key, snapshot: "none".into(), ..Volume::default() };
    let errors = AtomicI64::new(0);
    let problem = |path: &str, e: &dyn std::fmt::Display| {
        if errors.fetch_add(1, Relaxed) < 200 {
            eprintln!("Nicht lesbar: {path}: {e}");
        }
    };
    let (jobs, todo) = bounded::<Job>(512);
    let (order, ordered) = bounded::<Ordered>(4096);
    let mut tree = Tree { buf: vec![], ids: vec![] };
    thread::scope(|s| -> Result<()> {
        for _ in 0..READERS {
            let todo = todo.clone();
            s.spawn(move || {
                let mut ch = Chunker::default();
                for mut j in todo {
                    let r = content(&mut j.node, &j.path, &mut ch, to);
                    let _ = j.done.send((j.node, r));
                }
            });
        }
        drop(todo);
        let walk = s.spawn(move || {
            let entry = |node: Node, path: Option<PathBuf>| match path {
                None => order.send(Ordered::Ready(node)).is_ok(),
                Some(path) => {
                    let (done, wait) = bounded(1);
                    order.send(Ordered::Wait(wait)).is_ok() && jobs.send(Job { node, path, done }).is_ok()
                }
            };
            Walk::new(skip, entry, |p: &str, e: io::Error| problem(p, &e)).run(root)
        });
        // Bei einem Fehler endet die Schleife. `ordered` fällt dann weg, und
        // der Durchlauf hört von selbst auf.
        for o in ordered {
            let node = match o {
                Ordered::Ready(n) => n,
                Ordered::Wait(r) => match r.recv().context("abgebrochen")? {
                    (n, Ok(())) => n,
                    (n, Err(e)) => {
                        ensure!(!to.failed.load(Relaxed), "abgebrochen");
                        problem(&n.path, &e);
                        continue;
                    }
                },
            };
            if node.kind == Kind::File {
                vol.files += 1;
                vol.bytes += node.size;
            }
            tree.write(&node, to)?;
        }
        walk.join().expect("Durchlauf abgestürzt").with_context(|| format!("Quelle {} nicht lesbar", root.display()))?;
        tree.cut(to, 0)
    })?;
    vol.tree = tree.ids;
    vol.errors = errors.into_inner();
    Ok(vol)
}

fn zones(now: &jiff::ZonedDateTime) -> Vec<Zone> {
    let tz = now.time_zone();
    let mut z: Vec<_> =
        tz.preceding(now.timestamp()).take(20).map(|t| Zone { from: t.timestamp().as_second(), offset: t.offset().seconds() }).collect();
    if z.is_empty() {
        z.push(Zone { from: 0, offset: now.offset().seconds() });
    }
    z
}

/// Sichert `paths` in eine neue Datei im Ordner `to`.
pub fn run(to: &Path, paths: &[PathBuf], pass: &str) -> Result<PathBuf> {
    let to = fs::canonicalize(to).with_context(|| format!("Zielordner {}", to.display()))?;
    let now = jiff::ZonedDateTime::now();
    let rnd = format!("{:06x}", now.timestamp().as_nanosecond() as u64 & 0xff_ffff);
    let host = rustix::system::uname().nodename().to_string_lossy().into_owned();
    let mut snap = Snapshot {
        id: format!("{}-{rnd}", now.timestamp().strftime("%Y%m%dT%H%M%S")),
        hostname: host.clone(),
        os: "linux".into(),
        kind: "files".into(),
        time: now.timestamp().to_string(),
        ..Snapshot::default()
    };
    let info = Info {
        snapshot_id: snap.id.clone(),
        hostname: host.clone(),
        os: snap.os.clone(),
        kind: snap.kind.clone(),
        time: snap.time.clone(),
        zones: zones(&now),
    };
    let file = to.join(format!("{host}_{}.bastion", now.strftime("%Y-%m-%d_%H%M")));
    let part = PathBuf::from(format!("{}.teil", file.display()));
    let f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part).with_context(|| part.display().to_string())?;
    let r = store(f, &part, paths, pass, &info, &mut snap).and_then(|()| Ok(fs::rename(&part, &file)?));
    if r.is_err() {
        let _ = fs::remove_file(&part);
    }
    r.map(|()| file)
}

fn store(f: File, part: &Path, paths: &[PathBuf], pass: &str, info: &Info, snap: &mut Snapshot) -> Result<()> {
    let w = Writer::new(f, pass, info)?;
    let (failed, error, new) = (AtomicBool::new(false), Mutex::new(None), AtomicI64::new(0));
    let (queue, blocks) = bounded::<(Id, Vec<u8>)>(16);
    let r = thread::scope(|s| -> Result<()> {
        for _ in 0..PACKERS {
            let (blocks, mut p) = (blocks.clone(), Packer::new()?);
            let (w, failed, error, new) = (&w, &failed, &error, &new);
            s.spawn(move || {
                for (id, b) in blocks {
                    // nach einem Fehler nur noch leeren, damit niemand wartet
                    if failed.load(Relaxed) {
                        continue;
                    }
                    match w.put(&mut p, id, &b) {
                        Ok(n) => _ = new.fetch_add(n as i64, Relaxed),
                        Err(e) => {
                            error.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(e);
                            failed.store(true, Relaxed);
                        }
                    }
                }
            });
        }
        let sink = Sink { w: &w, queue, failed: &failed };
        for p in paths {
            let p = std::path::absolute(p)?;
            if !p.exists() {
                eprintln!("Pfad {} nicht gefunden", p.display());
                snap.warnings.push(format!("{} nicht gefunden", p.display()));
                continue;
            }
            snap.volumes.push(volume(&p, part, &sink)?);
        }
        Ok(())
    });
    if let Some(e) = error.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(e);
    }
    r?;
    let Some(v) = snap.volumes.first_mut() else { bail!("keine der angegebenen Quellen existiert") };
    v.new_bytes = new.into_inner();
    let (files, bytes): (i64, i64) = snap.volumes.iter().map(|v| (v.files, v.bytes)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    println!("{files} Dateien, {} MiB", bytes >> 20);
    w.finish(snap)
}
