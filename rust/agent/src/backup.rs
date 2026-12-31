//! Sichert Ordner und ganze Systeme.
//!
//! Ein Thread geht durch die Ordner, acht lesen Dateien und zerlegen sie.
//! Der Baum entsteht in der Reihenfolge des Durchlaufs.

use crate::client::Store;
use crate::clock;
use crate::exclude::{self, Excludes};
use crate::hardware;
use crate::report::{Outcome, Report};
use crate::say;
use crate::system::{self, Snaps, Source};
use crate::upload::Uploader;
use crate::walk::{Place, walk};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::chunker::{self, Chunker};
use bastion_core::model::{Blob, ChunkReader, Id, Kind, Node, Snapshot, Volume, nullable, read_tree};
use bastion_core::{human, layout, random};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

const READERS: usize = 8;
const INLINE: usize = 4096;

/// Auftrag vom Server.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Params {
    pub plan_id: i64,
    /// `image`, `files` oder `vm`
    pub kind: String,
    #[serde(deserialize_with = "nullable")]
    pub paths: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub excludes: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub skip_volumes: Vec<String>,
    /// Speicherorte des Servers, wenn er auf diesem Rechner läuft.
    #[serde(deserialize_with = "nullable")]
    pub exclude_paths: Vec<String>,
    pub parent: String,
    pub bandwidth_kbps: i64,
    pub use_snapshot: bool,
}

/// Der Verzeichnisbaum als JSON-Zeilen, zerlegt wie eine Datei.
#[derive(Default)]
pub struct Tree {
    buf: Vec<u8>,
    ids: Vec<Id>,
}

impl Tree {
    pub fn write(&mut self, n: &Node, up: &Uploader) -> Result<()> {
        serde_json::to_writer(&mut self.buf, n)?;
        self.buf.push(b'\n');
        if self.buf.len() >= 2 * chunker::MAX { self.cut(up, chunker::MAX) } else { Ok(()) }
    }

    fn cut(&mut self, up: &Uploader, keep: usize) -> Result<()> {
        let mut at = 0;
        while self.buf.len() - at > keep {
            let n = chunker::cut(&self.buf[at..]);
            self.ids.push(up.add(&self.buf[at..at + n])?);
            at += n;
        }
        self.buf.drain(..at);
        Ok(())
    }

    pub fn finish(mut self, up: &Uploader) -> Result<Vec<Id>> {
        self.cut(up, 0)?;
        Ok(self.ids)
    }
}

type Done = (Node, Result<()>);

struct Job {
    node: Node,
    place: Place,
    done: Sender<Done>,
}

enum Ordered {
    Ready(Node),
    Wait(Receiver<Done>),
}

fn content(n: &mut Node, place: &Place, ch: &mut Chunker, up: &Uploader, read: &AtomicI64) -> Result<()> {
    let mut f = place.open()?;
    let mut head = Vec::with_capacity(INLINE + 1);
    (&mut f).take(INLINE as u64 + 1).read_to_end(&mut head)?;
    if head.len() <= INLINE {
        n.stream_size = head.len() as i64;
        n.inline = (!head.is_empty()).then_some(Blob(head));
        return Ok(());
    }
    ch.reset(&head);
    while let Some(b) = ch.next(&mut f)? {
        n.chunks.push(up.add(b)?);
        n.stream_size += b.len() as i64;
        read.fetch_add(b.len() as i64, Relaxed);
    }
    Ok(())
}

/// Dateien der vorigen Sicherung. Unveränderte werden nicht noch einmal gelesen.
type Known = HashMap<String, Node>;

fn unchanged(old: &Node, n: &Node) -> bool {
    let key = |n: &Node| (n.size, n.mtime, n.ctime, n.mode, n.uid, n.gid);
    key(old) == key(n) && (old.inline.is_some() || !old.chunks.is_empty() || old.stream_size == 0)
}

fn known(store: &dyn Store, old: &Volume, windows: bool) -> Result<Known> {
    let mut known = Known::new();
    read_tree(ChunkReader::new(&old.tree, |id| store.get(id)), |mut n| {
        if n.kind == Kind::File || windows && n.kind == Kind::Dir {
            let path = std::mem::take(&mut n.path);
            n.xattrs.clear();
            n.file_id = String::new();
            known.insert(path, n);
        }
        Ok(())
    })?;
    Ok(known)
}

struct Run<'a> {
    store: &'a dyn Store,
    rep: &'a Report,
    p: &'a Params,
    up: &'a Uploader,
    /// Das gesicherte System ist ein Windows.
    windows: bool,
    /// Das System auf den Quellen läuft nicht: `import` oder `offline`.
    idle: Option<&'static str>,
    snaps: Option<&'a Snaps>,
    total: i64,
    files: i64,
    bytes: i64,
    /// So viele unlesbare Dateien stehen schon im Protokoll.
    named: AtomicI64,
}

impl Run<'_> {
    fn excludes(&self, src: &Source) -> Excludes {
        let mut e = Excludes::new(self.windows);
        self.p.excludes.iter().for_each(|x| e.add(&src.path, x));
        for x in &self.p.exclude_paths {
            if e.add_below(&src.path, x) {
                say!(self.rep, "Ohne {x} (Speicherort des Backup-Servers)");
            }
        }
        if self.p.kind == "image" {
            exclude::system(self.windows).iter().for_each(|x| e.add("", x));
        }
        e
    }

    fn volume(&mut self, src: &Source, old: Option<&Volume>, warnings: &mut Vec<String>) -> Result<Volume> {
        let rep = self.rep;
        let mut vol = Volume {
            key: src.key.clone(),
            root: src.path.clone(),
            fs: src.fs.clone(),
            label: src.label.clone(),
            uuid: src.uuid.clone(),
            size: src.size,
            used: src.used,
            snapshot: "none".into(),
            win_stream: self.windows,
            ..Volume::default()
        };
        let mut snap = None;
        if let Some(how) = self.idle {
            // Da ändert sich nichts
            vol.root = if self.windows { format!("{}\\", src.key) } else { src.key.clone() };
            vol.snapshot = how.into();
        } else if let Some(snaps) = self.snaps {
            let (mount, rel) = system::volume_of(&src.path);
            if !Snaps::TOGETHER {
                say!(rep, "Erstelle Snapshot von {mount}");
            }
            let s = snaps.of(&mount)?;
            vol.snapshot = s.kind.into();
            if let Some(w) = &s.warning {
                say!(rep, "Warnung: {w}");
                warnings.push(w.clone());
            }
            snap = Some((s, rel));
        }
        let root = snap.as_ref().map_or_else(|| PathBuf::from(&src.path), |(s, rel)| s.root.join(rel));
        let skip = self.excludes(src);
        let known = match old.map(|v| known(self.store, v, self.windows)) {
            None => Known::new(),
            Some(Ok(k)) => {
                say!(rep, "Inkrementell: {} bekannte Dateien aus dem letzten Backup", k.len());
                k
            }
            Some(Err(e)) => {
                say!(rep, "Vorheriger Verzeichnisbaum nicht lesbar, lese alles: {e:#}");
                Known::new()
            }
        };
        say!(rep, "Sichere {}", src.key);
        self.read(&root, &skip, &known, &mut vol)?;
        say!(rep, "{}: {} Dateien, {}", src.key.trim_end_matches(':'), vol.files, human(vol.bytes));
        Ok(vol)
    }

    fn read(&mut self, root: &Path, skip: &Excludes, known: &Known, vol: &mut Volume) -> Result<()> {
        let (up, rep, named, errors) = (self.up, self.rep, &self.named, AtomicI64::new(0));
        let problem = |path: &str, e: &dyn std::fmt::Display| {
            errors.fetch_add(1, Relaxed);
            if named.fetch_add(1, Relaxed) < 200 {
                say!(rep, "Nicht lesbar: {path}: {e:#}");
            }
        };
        // Gelesen, auch aus Dateien, die noch nicht fertig sind
        let read = &AtomicI64::new(0);
        let (jobs, todo) = bounded::<Job>(512);
        let (order, ordered) = bounded::<Ordered>(4096);
        let (mut tree, mut last) = (Tree::default(), Instant::now());
        thread::scope(|s| -> Result<()> {
            for _ in 0..READERS {
                let todo = todo.clone();
                s.spawn(move || {
                    let mut ch = Chunker::default();
                    for mut j in todo {
                        let mut r = content(&mut j.node, &j.place, &mut ch, up, read);
                        if r.is_err() && !up.failed() && j.place.other_way() {
                            (j.node.chunks, j.node.inline, j.node.stream_size) = (vec![], None, 0);
                            r = content(&mut j.node, &j.place, &mut ch, up, read);
                        }
                        let _ = j.done.send((j.node, r));
                    }
                });
            }
            drop(todo);
            let windows = self.windows;
            let walk = s.spawn(move || {
                let entry = |mut node: Node, place: Option<Place>| {
                    let Some(place) = place else { return order.send(Ordered::Ready(node)).is_ok() };
                    if let Some(old) = known.get(&node.path).filter(|o| unchanged(o, &node) && !exclude::always_read(windows, &node.path)) {
                        up.mark_known(&old.chunks);
                        (node.chunks, node.inline, node.stream_size) = (old.chunks.clone(), old.inline.clone(), old.stream_size);
                        return order.send(Ordered::Ready(node)).is_ok();
                    }
                    let (done, wait) = bounded(1);
                    order.send(Ordered::Wait(wait)).is_ok() && jobs.send(Job { node, place, done }).is_ok()
                };
                walk(windows, root, skip, entry, |p: &str, e: io::Error| problem(p, &e))
            });
            // Bei einem Fehler endet die Schleife. `ordered` fällt dann weg,
            // und der Durchlauf hört von selbst auf.
            let mut show = |vol: &Volume, unread: i64, path: &str| {
                if last.elapsed() > Duration::from_secs(2) {
                    last = Instant::now();
                    rep.update(|p| {
                        p.set(self.files + vol.files, self.bytes + vol.bytes.max(unread + read.load(Relaxed)), self.total);
                        if !path.is_empty() {
                            p.message = format!("{}: {path}", vol.key.trim_end_matches(':'));
                        }
                    });
                }
            };
            let mut unread = 0; // steht schon fertig im Verzeichnis oder in der vorigen Sicherung
            for o in ordered {
                ensure!(!up.failed(), "abgebrochen");
                let node = match o {
                    Ordered::Ready(n) => {
                        unread += if n.kind == Kind::File { n.size } else { 0 };
                        n
                    }
                    Ordered::Wait(r) => match loop {
                        match r.recv_timeout(Duration::from_secs(2)) {
                            Err(RecvTimeoutError::Timeout) => show(vol, unread, ""),
                            done => break done,
                        }
                    }
                    .context("abgebrochen")?
                    {
                        (n, Ok(())) => n,
                        (n, Err(e)) => {
                            ensure!(!up.failed(), "abgebrochen");
                            problem(&n.path, &e);
                            if n.kind != Kind::Dir {
                                continue;
                            }
                            Node { chunks: vec![], inline: None, stream_size: 0, ..n } // ohne Rechte, aber mit Inhalt
                        }
                    },
                };
                if node.kind == Kind::File {
                    vol.files += 1;
                    vol.bytes += node.size;
                }
                show(vol, unread, &node.path);
                tree.write(&node, up)?;
            }
            let hint = walk.join().expect("Durchlauf abgestürzt").with_context(|| format!("Quelle {} nicht lesbar", root.display()))?;
            if let Some(why) = hint.filter(|_| vol.fs.eq_ignore_ascii_case("ntfs")) {
                say!(rep, "Langsamer, alles nur über Windows gelesen: {why}");
            }
            Ok(())
        })?;
        vol.tree = tree.finish(up)?;
        vol.errors = errors.into_inner();
        self.files += vol.files;
        self.bytes += vol.bytes;
        Ok(())
    }
}

pub fn new_id() -> Result<String> {
    let [a, b, c] = random::<3>()?;
    Ok(format!("{}-{a:02x}{b:02x}{c:02x}", clock::utc().strftime("%Y%m%dT%H%M%S")))
}

/// Kopf einer neuen Sicherung dieses Rechners.
pub fn describe(agent: &str, p: &Params) -> Result<Snapshot> {
    Ok(Snapshot {
        id: new_id()?,
        agent_id: agent.into(),
        hostname: system::hostname(),
        os: std::env::consts::OS.into(),
        plan_id: p.plan_id,
        kind: p.kind.clone(),
        time: clock::utc().to_string(),
        parent: p.parent.clone(),
        machine: Some(serde_json::to_value(hardware::collect())?),
        os_version: hardware::environment(),
        ..Snapshot::default()
    })
}

/// Fragt vor dem Lesen, ob der Speicher `need` Byte aufnehmen kann.
pub type SpaceCheck<'a> = &'a dyn Fn(i64, bool) -> Result<()>;

/// Sichert, was `p` nennt. `snap` ist der Kopf aus `describe`.
pub fn run(store: Arc<dyn Store>, rep: &Report, p: &Params, mut snap: Snapshot, space: SpaceCheck) -> Result<Outcome> {
    let old = match &*p.parent {
        "" => None,
        id => store.snapshot(id).inspect_err(|e| say!(rep, "Vorheriges Backup {id} nicht lesbar, alle Dateien werden gelesen: {e:#}")).ok(),
    };
    let mut missing = vec![];
    let sources = match &*p.kind {
        "image" => image(rep, p, &mut snap)?,
        _ => folders(rep, p, &mut missing, &mut snap.warnings)?,
    };
    space(sources.iter().map(|s| s.used).sum(), p.parent.is_empty())?;
    let mut out = save(store, rep, p, snap, &sources, old.as_ref(), None)?;
    if !missing.is_empty() {
        out.message += &format!(". Nicht gefunden: {}", missing.join(", "));
    }
    Ok(out)
}

/// Friert die Volumes aller Quellen ein.
fn freeze(rep: &Report, sources: &[Source], warnings: &mut Vec<String>) -> Result<Snaps> {
    let mut mounts: Vec<String> = vec![];
    for s in sources {
        let m = system::volume_of(&s.path).0;
        if !mounts.iter().any(|x| x.eq_ignore_ascii_case(&m)) {
            mounts.push(m);
        }
    }
    if Snaps::TOGETHER {
        say!(rep, "Erstelle Snapshot von {}", mounts.join(", "));
    }
    let snaps = Snaps::create(&mounts)?;
    if !snaps.info.is_empty() {
        rep.log(snaps.info);
    }
    if let Some(w) = &snaps.warning {
        say!(rep, "Warnung: {w}");
        warnings.push(w.clone());
    }
    Ok(snaps)
}

/// Liest `sources` und schließt die Sicherung ab.
pub fn save(
    store: Arc<dyn Store>,
    rep: &Report,
    p: &Params,
    mut snap: Snapshot,
    sources: &[Source],
    old: Option<&Snapshot>,
    idle: Option<&'static str>,
) -> Result<Outcome> {
    let total = sources.iter().map(|s| s.used).sum();
    let wanted = idle.is_none() && !sources.is_empty() && (p.use_snapshot || p.kind == "image");
    let snaps = wanted.then(|| freeze(rep, sources, &mut snap.warnings)).transpose()?;
    let (files, bytes, new) = thread::scope(|s| -> Result<_> {
        let up = Uploader::start(s, store.clone(), &rep.cancel, p.bandwidth_kbps);
        rep.update(|p| p.set(0, 0, total));
        let windows = snap.os == "windows";
        let mut run = Run {
            store: &*store,
            rep,
            p,
            windows,
            up: &up,
            idle,
            snaps: snaps.as_ref(),
            total,
            files: 0,
            bytes: 0,
            named: AtomicI64::new(0),
        };
        let read = sources.iter().try_for_each(|src| {
            let old = old.iter().flat_map(|o| &o.volumes).find(|v| v.key == src.key);
            snap.volumes.push(run.volume(src, old, &mut snap.warnings).with_context(|| src.key.clone())?);
            Ok(())
        });
        let (files, bytes) = (run.files, run.bytes);
        // Der Fehler der Übertragung sagt mehr als der Abbruch danach
        let new = up.finish();
        match (read, new) {
            (Err(e), Ok(_)) | (_, Err(e)) => Err(e),
            (Ok(()), Ok(n)) => Ok((files, bytes, n)),
        }
    })?;
    let again = snaps.as_ref().is_some_and(|s| s.again);
    drop(snaps);
    if let Some(v) = snap.volumes.first_mut() {
        v.new_bytes = new;
    }
    store.finish(&snap).context("Backup konnte nicht abgeschlossen werden")?;
    let mut msg = format!("{files} Dateien, {}, davon {} neu übertragen", human(bytes), human(new));
    let errors: i64 = snap.volumes.iter().map(|v| v.errors).sum();
    if errors > 0 {
        msg += &format!(", {errors} Dateien nicht lesbar");
    }
    Ok(Outcome { snapshot_id: snap.id, again, ..Outcome::ok(msg) })
}

fn folders(rep: &Report, p: &Params, missing: &mut Vec<String>, warnings: &mut Vec<String>) -> Result<Vec<Source>> {
    let mut out = vec![];
    for path in p.paths.iter().map(|x| x.trim()).filter(|x| !x.is_empty()) {
        match std::fs::metadata(path) {
            Ok(_) => out.push(Source { key: path.into(), path: path.into(), ..Source::default() }),
            Err(e) => {
                say!(rep, "Pfad {path}: {e}");
                warnings.push(format!("{path} nicht gefunden"));
                missing.push(path.into());
            }
        }
    }
    ensure!(!out.is_empty(), "keine der angegebenen Quellen existiert");
    Ok(out)
}

fn image(rep: &Report, p: &Params, snap: &mut Snapshot) -> Result<Vec<Source>> {
    let mut m = system::layout()?;
    for n in &m.not_included {
        say!(rep, "Nicht im Systemabbild: {n}. VMs darauf mit einem VM-Backup sichern, Ordner mit einem Datei-Backup");
    }
    // Wer sie im Plan abgewählt hat, weiß es schon
    let known = |v: &String| p.skip_volumes.iter().any(|s| s.trim().trim_end_matches(['/', '\\']).eq_ignore_ascii_case(v));
    let missing: Vec<_> = m.missing.iter().filter(|v| !known(v)).map(String::as_str).collect();
    if missing.contains(&"/") {
        snap.warnings.push(
            "Das System selbst (/) ist nicht im Systemabbild: Aus diesem Backup lässt sich kein startfähiges System wiederherstellen"
                .into(),
        );
    }
    if !missing.is_empty() {
        snap.warnings.push(format!("Nicht im Systemabbild: {}. Bitte mit einem Datei-Backup sichern", missing.join(", ")));
    }
    let mut skip = p.skip_volumes.clone();
    if cfg!(windows) {
        skip.extend(p.excludes.iter().filter_map(|e| layout::drive(e))); // `F:\*` meint das Laufwerk selbst
    }
    let (skipped, kept) = m.skip_volumes(&skip);
    for k in skipped {
        say!(rep, "Ohne Volume {k} (im Plan abgewählt)");
    }
    for k in kept {
        say!(rep, "Volume {k} wird trotzdem gesichert: ohne es startet das wiederhergestellte System nicht");
        snap.warnings.push(format!("{k} ist zum Starten nötig und wurde trotz Abwahl gesichert"));
    }
    let sources = system::sources(&m);
    if sources.is_empty() {
        bail!("keine sicherbaren Volumes gefunden");
    }
    for d in m.disks.iter().filter(|d| d.system) {
        say!(rep, "Systemdatenträger {}: {}, {}, {} Partitionen", d.number, d.model, human(d.size), d.partitions.len());
    }
    snap.layout = Some(serde_json::to_value(m)?);
    Ok(sources)
}
