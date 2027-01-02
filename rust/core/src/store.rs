//! Der Blockspeicher eines Speicherorts, gleich mit der Go-Version 0.7.0.
//!
//! Ein Block liegt als `BSC1 | Nonce | AES-256-GCM(zstd(Inhalt))` in einem
//! Pack. Seine Nummer geht in die Prüfsumme ein, deshalb lässt sich kein
//! Block gegen einen anderen tauschen.
//!
//! ```text
//! packs/ab/<pack>.pack   "BPK1", dann je Block: Nummer | Länge | Block
//! packs/ab/<pack>.idx    wo die Blöcke eines fertigen Packs liegen
//! chunks/ab/cd/<nummer>  bis 0.3.2: eine Datei je Block, wird noch gelesen
//! index.cache            alle Verzeichnisse in einer Datei, für den Start
//! ```
//!
//! Ein Pack lässt sich auch ohne Verzeichnis lesen. Nach einem Absturz fehlt
//! nur, was noch nicht bestätigt war.

use crate::model::Id;
use crate::{decompress, key, random};
use anyhow::{Context, Result, anyhow, bail, ensure};
use ring::aead::{Aad, LessSafeKey, NONCE_LEN, Nonce};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind::{NotADirectory, NotFound};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime};

const MAGIC: &[u8; 4] = b"BSC1";
const PACK: &[u8; 4] = b"BPK1";
const IDX: &[u8; 4] = b"BPI1";
const CACHE: &[u8; 4] = b"BIC1";
const TAG: usize = 16;
const MIN_BLOB: usize = MAGIC.len() + NONCE_LEN + TAG;
const MAX_BLOB: usize = 32 << 20;
const REC: usize = 32 + 4;
const ENTRY: usize = 32 + 8 + 4;
/// Ab so viel ungenutztem Platz (in Prozent) wird ein Pack neu geschrieben.
const REPACK_DEAD: u64 = 30;
const DAY: Duration = Duration::from_secs(24 * 3600);

/// Ein Block fehlt im Speicher.
#[derive(Debug)]
pub struct Missing(pub Id);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Datenblock {} fehlt", self.0)
    }
}

impl std::error::Error for Missing {}

/// Wo ein Block liegt. Bewusst klein: Bei Millionen Blöcken bestimmt das den
/// Speicherbedarf des Servers. `pack` ist die Stelle in `State::packs`.
#[derive(Clone, Copy, PartialEq)]
struct Loc {
    pack: u32,
    off: u32,
    len: u32,
}

type PackId = [u8; 16];

struct Pack {
    id: PackId,
    size: u64,
    state: PackState,
}

#[derive(PartialEq)]
enum PackState {
    Open,
    Done,
    /// Gelöscht. Die Stelle bleibt, damit die anderen Nummern gelten.
    Gone,
}

struct OpenPack {
    pack: u32,
    f: File,
    entries: Vec<(Id, u32, u32)>,
    dirty: bool,
}

struct State {
    idx: HashMap<Id, Loc>,
    packs: Vec<Pack>,
    open: Option<OpenPack>,
    /// Es kann noch Dateien im alten Format geben.
    loose: bool,
}

pub struct Store {
    dir: PathBuf,
    key: LessSafeKey,
    pack_size: u64,
    state: RwLock<State>,
}

#[derive(Default, Debug)]
pub struct CompactStats {
    pub chunks: u64,
    pub bytes: u64,
    pub freed: u64,
    /// Aus einzelnen Dateien in Packs verschoben.
    pub migrated: u64,
    /// Aus Packs mit viel ungenutztem Platz verschoben.
    pub repacked: u64,
}

/// Ein fertiges Pack.
pub struct PackInfo {
    pub name: String,
    pub size: u64,
    pub written: SystemTime,
}

pub struct ChunkInfo {
    pub id: Id,
    pub size: u64,
    pub modified: SystemTime,
}

// ---------- Hilfen ----------

#[cfg(unix)]
pub fn read_at(f: &File, b: &mut [u8], off: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, b, off)
}

#[cfg(unix)]
pub fn write_at(f: &File, b: &[u8], off: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, b, off)
}

#[cfg(windows)]
pub fn read_at(f: &File, mut b: &mut [u8], mut off: u64) -> io::Result<()> {
    while !b.is_empty() {
        match std::os::windows::fs::FileExt::seek_read(f, b, off)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => (b, off) = (&mut b[n..], off + n as u64),
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn write_at(f: &File, mut b: &[u8], mut off: u64) -> io::Result<()> {
    while !b.is_empty() {
        match std::os::windows::fs::FileExt::seek_write(f, b, off)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => (b, off) = (&b[n..], off + n as u64),
        }
    }
    Ok(())
}

/// Datei nur für den Besitzer, darf noch nicht vorhanden sein.
fn create(p: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(p)
}

fn mkdir(p: &Path, parents: bool) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(parents);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    match b.create(p) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && p.is_dir() => Ok(()),
        r => r,
    }
}

/// Sichert den Eintrag im Ordner. Windows kann Ordner so nicht öffnen.
fn sync_dir(p: &Path) {
    if let Ok(d) = File::open(p) {
        let _ = d.sync_all();
    }
}

/// Schreibt eine Datei so, dass sie nach einem Absturz ganz da ist oder gar nicht.
pub fn write_durable(p: &Path, data: &[u8]) -> Result<()> {
    let dir = p.parent().context("Pfad ohne Ordner")?;
    mkdir(dir, true)?;
    let mut tmp = p.as_os_str().to_owned();
    tmp.push(format!(".tmp{:x}", u64::from_le_bytes(random()?)));
    let tmp = PathBuf::from(tmp);
    let write = || -> io::Result<()> {
        let mut f = create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, p)
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| p.display().to_string());
    }
    sync_dir(dir);
    Ok(())
}

/// FNV-1a. Soll nur ein beschädigtes Verzeichnis erkennen, das dann aus dem
/// Pack neu entsteht.
fn checksum(b: &[u8]) -> u32 {
    b.iter().fold(2_166_136_261, |h, c| (h ^ u32::from(*c)).wrapping_mul(16_777_619))
}

fn hex(b: &PackId) -> String {
    format!("{:032x}", u128::from_be_bytes(*b))
}

fn pack_id(name: &str) -> Option<PackId> {
    let h = name.strip_suffix(".pack")?;
    (h.len() == 32).then(|| u128::from_str_radix(h, 16).ok().map(u128::to_be_bytes))?
}

/// Liest Zahlen fester Länge der Reihe nach, `None` am Ende der Daten.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*a)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }

    fn entries(&mut self) -> Option<Vec<(Id, u32, u32)>> {
        let n = self.u32()? as usize;
        if self.0.len() / ENTRY < n {
            return None;
        }
        (0..n).map(|_| Some((Id(self.take()?), u32::try_from(self.u64()?).ok()?, self.u32()?))).collect()
    }
}

/// Prüft Kennung und Prüfsumme und liefert den Inhalt dazwischen.
fn checked<'a>(b: &'a [u8], magic: &[u8; 4]) -> Option<Fields<'a>> {
    let (body, sum) = b.split_last_chunk::<4>()?;
    (body.starts_with(magic) && u32::from_le_bytes(*sum) == checksum(body)).then(|| Fields(&body[4..]))
}

fn put_entry(b: &mut Vec<u8>, id: &Id, off: u32, len: u32) {
    b.extend_from_slice(&id.0);
    b.extend_from_slice(&u64::from(off).to_le_bytes());
    b.extend_from_slice(&len.to_le_bytes());
}

fn write_idx(p: &Path, entries: &[(Id, u32, u32)]) -> Result<()> {
    let mut b = Vec::with_capacity(12 + entries.len() * ENTRY);
    b.extend_from_slice(IDX);
    b.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    entries.iter().for_each(|(id, off, len)| put_entry(&mut b, id, *off, *len));
    b.extend_from_slice(&checksum(&b).to_le_bytes());
    write_durable(p, &b)
}

fn read_idx(p: &Path) -> Result<Vec<(Id, u32, u32)>> {
    let b = fs::read(p)?;
    let mut f = checked(&b, IDX).context("Verzeichnis beschädigt")?;
    let e = f.entries().context("Verzeichnis beschädigt")?;
    ensure!(f.0.is_empty(), "Verzeichnis beschädigt");
    Ok(e)
}

/// Ruft `f` für jede Datei unter `dir` auf.
fn files(dir: &Path, f: &mut impl FnMut(&fs::DirEntry) -> Result<()>) -> Result<()> {
    for e in fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let e = e?;
        if e.file_type()?.is_dir() {
            files(&e.path(), f)?;
        } else {
            f(&e)?;
        }
    }
    Ok(())
}

/// Rest eines abgebrochenen Schreibvorgangs.
fn remove_old_temp(e: &fs::DirEntry) {
    if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d > DAY)) {
        let _ = fs::remove_file(e.path());
    }
}

fn has_entries(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some())
}

/// Liegt unter `dir` ein Bastion-Speicher?
pub fn exists(dir: &Path) -> bool {
    look(dir).unwrap_or(false)
}

/// Wie `exists`. Ein Fehler heißt: Der Ordner lässt sich gerade nicht lesen.
pub fn look(dir: &Path) -> io::Result<bool> {
    for d in ["packs", "chunks"] {
        match fs::metadata(dir.join(d)) {
            Ok(m) if m.is_dir() => return Ok(true),
            Err(e) if ![NotFound, NotADirectory].contains(&e.kind()) => return Err(e),
            _ => {}
        }
    }
    Ok(false)
}

impl State {
    fn add_pack(&mut self, id: PackId, size: u64, state: PackState) -> Result<u32> {
        let n = u32::try_from(self.packs.len()).context("zu viele Packs")?;
        self.packs.push(Pack { id, size, state });
        Ok(n)
    }

    fn add_done(&mut self, id: PackId, size: u64, entries: Vec<(Id, u32, u32)>) -> Result<()> {
        let pack = self.add_pack(id, size, PackState::Done)?;
        self.idx.extend(entries.into_iter().map(|(id, off, len)| (id, Loc { pack, off, len })));
        Ok(())
    }
}

impl Store {
    /// Öffnet einen Speicher und legt ihn an, wenn es ihn nicht gibt.
    pub fn open(dir: &Path, secret: &[u8; 32]) -> Result<Self> {
        for d in ["chunks", "packs"] {
            mkdir(&dir.join(d), true).with_context(|| dir.display().to_string())?;
        }
        let mut s = Self {
            dir: dir.to_owned(),
            key: key(secret),
            pack_size: 64 << 20,
            state: RwLock::new(State { idx: HashMap::new(), packs: vec![], open: None, loose: has_entries(&dir.join("chunks")) }),
        };
        s.load()?;
        Ok(s)
    }

    /// Liegen unter `dir` Blöcke, die dieser Schlüssel nicht öffnet? Sie
    /// gälten sonst als schon gesichert und kämen nie zurück. Ändert nichts,
    /// denn `open` schnitte fremde Packs womöglich ab.
    pub fn foreign(dir: &Path, secret: &[u8; 32]) -> Result<bool> {
        let s = Self {
            dir: dir.to_owned(),
            key: key(secret),
            pack_size: 0,
            state: RwLock::new(State { idx: HashMap::new(), packs: vec![], open: None, loose: true }),
        };
        // Ein paar Stichproben, einzelne davon können beschädigt sein
        let (mut good, mut bad) = (0, 0);
        for (sub, first) in [("packs", true), ("chunks", false)] {
            if !dir.join(sub).is_dir() {
                continue;
            }
            for e in fs::read_dir(dir.join(sub))? {
                if good + bad >= 16 {
                    break;
                }
                if !e.as_ref().is_ok_and(|e| e.path().is_dir()) {
                    continue;
                }
                let mut one = None;
                files(&e?.path(), &mut |f| {
                    if one.is_none() {
                        one = if first { s.first_blob(&f.path()) } else { s.loose_blob(f) };
                    }
                    Ok(())
                })?;
                match one {
                    Some(true) => good += 1,
                    Some(false) => bad += 1,
                    None => {}
                }
            }
        }
        Ok(bad > good)
    }

    /// Lässt sich der erste Block eines Packs öffnen?
    fn first_blob(&self, p: &Path) -> Option<bool> {
        let (f, mut head) = (File::open(p).ok()?, [0; 4 + REC]);
        read_at(&f, &mut head, 0).ok()?;
        let mut h = Fields(head.strip_prefix(PACK)?);
        let (id, len) = (h.take().map(Id)?, h.u32()? as usize);
        let mut b = vec![0; Some(len).filter(|n| (MIN_BLOB..=MAX_BLOB).contains(n))?];
        read_at(&f, &mut b, head.len() as u64).ok()?;
        Some(self.unseal(&id, b).is_ok())
    }

    fn loose_blob(&self, f: &fs::DirEntry) -> Option<bool> {
        let id = f.file_name().to_str()?.parse().ok()?;
        Some(self.unseal(&id, fs::read(f.path()).ok()?).is_ok())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    // Eine Panik unter der Sperre lässt das Verzeichnis gültig: Es ändert sich
    // immer erst nach dem Schreiben.
    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn pack_file(&self, id: &PackId, ext: &str) -> PathBuf {
        let h = hex(id);
        self.dir.join("packs").join(&h[..2]).join(format!("{h}.{ext}"))
    }

    fn loose_file(&self, id: &Id) -> PathBuf {
        let h = id.to_string();
        self.dir.join("chunks").join(&h[..2]).join(&h[2..4]).join(h)
    }

    fn cache_file(&self) -> PathBuf {
        self.dir.join("index.cache")
    }

    // ---------- Laden ----------

    fn load(&mut self) -> Result<()> {
        let mut ids = vec![];
        files(&self.dir.join("packs"), &mut |e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if let Some(id) = pack_id(&name) {
                ids.push(id);
            } else if !name.ends_with(".pack") && !name.ends_with(".idx") {
                remove_old_temp(e);
            }
            Ok(())
        })?;
        // Gilt genau einmal: Nach einem Absturz zählen wieder die einzelnen
        // Verzeichnisse.
        let mut cached = self.read_cache().unwrap_or_default();
        match fs::remove_file(self.cache_file()) {
            Err(e) if e.kind() != NotFound => return Err(e).context("index.cache"),
            _ => {}
        }
        let mut loaded = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some((size, entries)) = cached.remove(&id) {
                loaded.push((id, size, entries));
                continue;
            }
            let entries = match read_idx(&self.pack_file(&id, "idx")) {
                Ok(e) => Some(e),
                Err(_) => self.recover(&id).with_context(|| format!("Pack {}", hex(&id)))?,
            };
            if let Some(entries) = entries {
                loaded.push((id, fs::metadata(self.pack_file(&id, "pack"))?.len(), entries));
            }
        }
        let st = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        st.idx.reserve(loaded.iter().map(|l| l.2.len()).sum());
        loaded.into_iter().try_for_each(|(id, size, entries)| st.add_done(id, size, entries))
    }

    /// Baut das Verzeichnis eines Packs neu auf und schneidet einen halben
    /// Block am Ende ab. Jeder Block wird entschlüsselt: Eine spätere
    /// Sicherung verlässt sich darauf, dass er da ist. `None`: Das Pack war
    /// leer und ist gelöscht.
    fn recover(&self, id: &PackId) -> Result<Option<Vec<(Id, u32, u32)>>> {
        let p = self.pack_file(id, "pack");
        let f = OpenOptions::new().read(true).write(true).open(&p)?;
        let size = f.metadata()?.len();
        let mut head = [0; 4];
        if read_at(&f, &mut head, 0).is_err() || head != *PACK {
            ensure!(size <= 4, "kein Bastion-Pack (Kennung fehlt)");
            drop(f);
            fs::remove_file(&p)?;
            return Ok(None);
        }
        let (mut off, mut entries, mut rec) = (4u64, vec![], [0; REC]);
        while off + REC as u64 <= size {
            read_at(&f, &mut rec, off)?;
            let mut h = Fields(&rec);
            let (Some(cid), Some(len)) = (h.take().map(Id), h.u32()) else { break };
            let start = off + REC as u64;
            if !(MIN_BLOB..=MAX_BLOB).contains(&(len as usize)) || start + u64::from(len) > size {
                break; // nie fertig geschrieben
            }
            let mut blob = vec![0; len as usize];
            read_at(&f, &mut blob, start)?;
            // ein beschädigter Block fällt weg, die danach bleiben
            if self.unseal(&cid, blob).is_ok() {
                entries.push((cid, u32::try_from(start).context("Pack ist zu groß")?, len));
            }
            off = start + u64::from(len);
        }
        if off < size {
            f.set_len(off)?;
        }
        f.sync_all()?;
        drop(f);
        if off == 4 {
            fs::remove_file(&p)?;
            return Ok(None);
        }
        write_idx(&self.pack_file(id, "idx"), &entries)?;
        Ok(Some(entries))
    }

    // ---------- Schneller Start ----------

    /// Schreibt alle Verzeichnisse in eine Datei. Nur als Letztes aufrufen,
    /// wenn niemand mehr schreibt.
    pub fn save_cache(&self) -> Result<()> {
        let mut b;
        {
            let st = self.read();
            let mut by_pack: Vec<Vec<(Id, Loc)>> = vec![vec![]; st.packs.len()];
            for (id, l) in &st.idx {
                by_pack[l.pack as usize].push((*id, *l));
            }
            let done = || st.packs.iter().zip(&by_pack).filter(|(p, _)| p.state == PackState::Done);
            b = Vec::with_capacity(12 + st.packs.len() * 28 + st.idx.len() * ENTRY);
            b.extend_from_slice(CACHE);
            b.extend_from_slice(&(done().count() as u32).to_le_bytes());
            for (p, entries) in done() {
                b.extend_from_slice(&p.id);
                b.extend_from_slice(&p.size.to_le_bytes());
                b.extend_from_slice(&(entries.len() as u32).to_le_bytes());
                entries.iter().for_each(|(id, l)| put_entry(&mut b, id, l.off, l.len));
            }
        }
        b.extend_from_slice(&checksum(&b).to_le_bytes());
        write_durable(&self.cache_file(), &b)
    }

    #[allow(clippy::type_complexity)]
    fn read_cache(&self) -> Option<HashMap<PackId, (u64, Vec<(Id, u32, u32)>)>> {
        let b = fs::read(self.cache_file()).ok()?;
        let mut f = checked(&b, CACHE)?;
        let n = f.u32()?;
        let packs = (0..n).map(|_| Some((f.take()?, (f.u64()?, f.entries()?)))).collect::<Option<_>>()?;
        f.0.is_empty().then_some(packs)
    }

    // ---------- Schreiben ----------

    /// Speichert Inhalt und liefert seine Nummer.
    pub fn put(&self, data: &[u8]) -> Result<Id> {
        let id = Id::of(data);
        if !self.has(&id) {
            self.seal_blob(id, &zstd::bulk::compress(data, 3)?)?;
        }
        Ok(id)
    }

    /// Speichert einen verdichteten Block von einem Agent. Er muss wirklich
    /// den Inhalt mit dieser Nummer ergeben.
    pub fn put_compressed(&self, id: Id, z: &[u8]) -> Result<()> {
        let plain = decompress(z).with_context(|| format!("Datenblock {id}: nicht lesbar"))?;
        ensure!(Id::of(&plain) == id, "Datenblock {id}: Prüfsumme falsch");
        if self.has(&id) { Ok(()) } else { self.seal_blob(id, z) }
    }

    fn seal_blob(&self, id: Id, z: &[u8]) -> Result<()> {
        let nonce = random::<NONCE_LEN>()?;
        let mut rec = Vec::with_capacity(REC + MIN_BLOB + z.len());
        rec.resize(REC, 0);
        rec.extend_from_slice(MAGIC);
        rec.extend_from_slice(&nonce);
        let start = rec.len();
        rec.extend_from_slice(z);
        let tag = self
            .key
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(id.0), &mut rec[start..])
            .ok()
            .context("Verschlüsseln")?;
        rec.extend_from_slice(tag.as_ref());
        self.append(id, rec, false)
    }

    /// Hängt einen Block an das offene Pack an. Vor ihm sind in `rec` `REC`
    /// Byte frei. `moved`: auch dann, wenn er schon in einem anderen Pack liegt.
    fn append(&self, id: Id, mut rec: Vec<u8>, moved: bool) -> Result<()> {
        let blob = rec.len() - REC;
        ensure!(blob <= MAX_BLOB, "Datenblock {id} ist zu groß");
        let len = blob as u32;
        rec[..32].copy_from_slice(&id.0);
        rec[32..REC].copy_from_slice(&len.to_le_bytes());

        let mut guard = self.write();
        let st = &mut *guard;
        if !moved && st.idx.contains_key(&id) {
            return Ok(());
        }
        if st.open.is_none() {
            self.new_pack(st)?;
        }
        let o = st.open.as_mut().expect("gerade angelegt");
        let size = &mut st.packs[o.pack as usize].size;
        let off = u32::try_from(*size + REC as u64).context("Pack ist zu groß")?;
        o.dirty = true;
        if let Err(e) = write_at(&o.f, &rec, *size) {
            // z. B. Platte voll: den Rest zurücknehmen, das Pack bleibt gültig
            let _ = o.f.set_len(*size);
            return Err(e).context("Speicherort schreiben");
        }
        *size += rec.len() as u64;
        let full = *size >= self.pack_size;
        o.entries.push((id, off, len));
        st.idx.insert(id, Loc { pack: o.pack, off, len });
        if full { self.finish_pack(st) } else { Ok(()) }
    }

    fn new_pack(&self, st: &mut State) -> Result<()> {
        let id = random()?;
        let p = self.pack_file(&id, "pack");
        let dir = p.parent().expect("liegt unter packs");
        // Nicht die Ordner darüber anlegen: Ist die Freigabe nicht mehr
        // eingehängt, darf nichts in den leeren Ordner darunter.
        mkdir(dir, false).with_context(|| dir.display().to_string())?;
        let f = create(&p).with_context(|| p.display().to_string())?;
        if let Err(e) = write_at(&f, PACK, 0) {
            drop(f);
            let _ = fs::remove_file(&p);
            return Err(e).context("Speicherort schreiben");
        }
        let pack = st.add_pack(id, PACK.len() as u64, PackState::Open)?;
        st.open = Some(OpenPack { pack, f, entries: vec![], dirty: true });
        Ok(())
    }

    /// Schließt das offene Pack ab: erst die Daten sichern, dann das Verzeichnis.
    fn finish_pack(&self, st: &mut State) -> Result<()> {
        let Some(o) = &mut st.open else { return Ok(()) };
        let pack = &mut st.packs[o.pack as usize];
        o.f.sync_all().context("Speicherort schreiben")?;
        o.dirty = false;
        if o.entries.is_empty() {
            pack.state = PackState::Gone;
            st.open = None;
            let _ = fs::remove_file(self.pack_file(&pack.id, "pack"));
            return Ok(());
        }
        write_idx(&self.pack_file(&pack.id, "idx"), &o.entries)?;
        pack.state = PackState::Done;
        st.open = None;
        Ok(())
    }

    /// Bringt alles bisher Gespeicherte sicher auf die Platte. Erst danach darf
    /// der Server eine Sicherung annehmen.
    pub fn flush(&self) -> Result<()> {
        let mut st = self.write();
        let st = &mut *st;
        if let Some(o) = st.open.as_mut().filter(|o| o.dirty) {
            o.f.sync_all().context("Speicherort schreiben")?;
            sync_dir(self.pack_file(&st.packs[o.pack as usize].id, "pack").parent().expect("liegt unter packs"));
            o.dirty = false;
        }
        Ok(())
    }

    /// Schließt das offene Pack ab. Der nächste Block beginnt ein neues.
    pub fn seal(&self) -> Result<()> {
        self.finish_pack(&mut self.write())
    }

    // ---------- Lesen ----------

    pub fn has(&self, id: &Id) -> bool {
        let loose = {
            let st = self.read();
            if st.idx.contains_key(id) {
                return true;
            }
            st.loose
        };
        // kürzer als ein leerer Block: abgebrochen geschrieben
        loose && fs::metadata(self.loose_file(id)).is_ok_and(|m| m.len() >= MIN_BLOB as u64)
    }

    /// Der Block, wie er gespeichert ist, hinter `front` freien Byte.
    fn blob(&self, id: &Id, front: usize) -> Result<Vec<u8>> {
        let mut again = true;
        loop {
            let (path, l) = {
                let st = self.read();
                let Some(&l) = st.idx.get(id) else { break };
                if let Some(o) = st.open.as_ref().filter(|o| o.pack == l.pack) {
                    let mut b = vec![0; front + l.len as usize];
                    read_at(&o.f, &mut b[front..], l.off.into()).with_context(|| format!("Datenblock {id}"))?;
                    return Ok(b);
                }
                (self.pack_file(&st.packs[l.pack as usize].id, "pack"), l)
            };
            let f = match File::open(&path) {
                Ok(f) => f,
                // beim Aufräumen gerade in ein anderes Pack verschoben
                Err(e) if e.kind() == NotFound && again => {
                    again = false;
                    continue;
                }
                Err(e) => return Err(e).with_context(|| format!("Datenblock {id}")),
            };
            let mut b = vec![0; front + l.len as usize];
            read_at(&f, &mut b[front..], l.off.into()).with_context(|| format!("Datenblock {id}"))?;
            return Ok(b);
        }
        match fs::read(self.loose_file(id)) {
            Ok(b) => Ok([vec![0; front], b].concat()),
            Err(e) if e.kind() == NotFound => bail!(Missing(*id)),
            Err(e) => Err(e).with_context(|| format!("Datenblock {id}")),
        }
    }

    fn unseal(&self, id: &Id, mut b: Vec<u8>) -> Result<Vec<u8>> {
        const HEAD: usize = MAGIC.len() + NONCE_LEN;
        ensure!(b.len() >= MIN_BLOB && b.starts_with(MAGIC), "Datenblock {id}: Anfang beschädigt");
        let nonce: [u8; NONCE_LEN] = b[MAGIC.len()..HEAD].try_into()?;
        let z = self
            .key
            .open_within(Nonce::assume_unique_for_key(nonce), Aad::from(id.0), &mut b, HEAD..)
            .map_err(|_| anyhow!("Datenblock {id}: beschädigt oder falscher Schlüssel"))?
            .len();
        b.truncate(z);
        Ok(b)
    }

    /// Größe des verdichteten Blocks, ohne ihn zu lesen.
    pub fn compressed_len(&self, id: &Id) -> Result<u64> {
        let packed = self.read().idx.get(id).map(|l| u64::from(l.len));
        let n = packed.map_or_else(|| fs::metadata(self.loose_file(id)).map(|m| m.len()), Ok);
        let n = n.with_context(|| format!("Datenblock {id}"))?;
        n.checked_sub(MIN_BLOB as u64).with_context(|| format!("Datenblock {id}: Anfang beschädigt"))
    }

    /// Der verdichtete Block, wie ihn ein Agent herunterlädt.
    pub fn get_compressed(&self, id: &Id) -> Result<Vec<u8>> {
        self.unseal(id, self.blob(id, 0)?)
    }

    pub fn get(&self, id: &Id) -> Result<Vec<u8>> {
        decompress(&self.get_compressed(id)?).with_context(|| format!("Datenblock {id}: nicht lesbar"))
    }

    pub fn verify(&self, id: &Id) -> Result<()> {
        ensure!(Id::of(&self.get(id)?) == *id, "Datenblock {id}: Prüfsumme falsch");
        Ok(())
    }

    /// Die Blöcke in der Reihenfolge, in der sie auf der Platte liegen. In
    /// jeder anderen springt der Kopf einer Festplatte für jeden Block.
    pub fn in_order(&self, ids: impl IntoIterator<Item = Id>) -> Vec<Id> {
        let st = self.read();
        let mut all: Vec<_> = ids.into_iter().map(|id| (st.idx.get(&id).map(|l| (l.pack, l.off)), id)).collect();
        drop(st);
        all.sort_unstable_by_key(|x| x.0);
        all.into_iter().map(|x| x.1).collect()
    }

    /// Alle fertigen Packs.
    pub fn packs(&self) -> Vec<PackInfo> {
        let done: Vec<_> = self.read().packs.iter().filter(|p| p.state == PackState::Done).map(|p| (p.id, p.size)).collect();
        done.into_iter()
            .filter_map(|(id, size)| {
                let written = fs::metadata(self.pack_file(&id, "pack")).and_then(|m| m.modified()).ok()?;
                Some(PackInfo { name: hex(&id), size, written })
            })
            .collect()
    }

    /// Die Blöcke dieser Packs, je Pack in der Reihenfolge auf der Platte.
    pub fn blocks_in(&self, names: &HashSet<String>) -> HashMap<String, Vec<Id>> {
        let st = self.read();
        let wanted: HashMap<u32, String> =
            st.packs.iter().zip(0..).map(|(p, n)| (n, hex(&p.id))).filter(|(_, name)| names.contains(name)).collect();
        let mut all: HashMap<&String, Vec<(u32, Id)>> = HashMap::new();
        for (id, l) in &st.idx {
            if let Some(name) = wanted.get(&l.pack) {
                all.entry(name).or_default().push((l.off, *id));
            }
        }
        all.into_iter()
            .map(|(name, mut ids)| {
                ids.sort_unstable_by_key(|x| x.0);
                (name.clone(), ids.into_iter().map(|x| x.1).collect())
            })
            .collect()
    }

    /// Kopiert einen Block unverändert, also noch verschlüsselt. Beide Speicher
    /// brauchen denselben Schlüssel. Liefert die Größe, 0 wenn er schon da ist.
    pub fn copy_to(&self, to: &Store, id: &Id) -> Result<u64> {
        if to.has(id) {
            return Ok(0);
        }
        let rec = self.blob(id, REC)?;
        let n = (rec.len() - REC) as u64;
        to.append(*id, rec, false)?;
        Ok(n)
    }

    /// Anzahl der Blöcke und belegter Platz.
    pub fn stats(&self) -> Result<(u64, u64)> {
        let (mut chunks, mut bytes, loose) = {
            let st = self.read();
            let bytes = st.packs.iter().filter(|p| p.state != PackState::Gone).map(|p| p.size).sum::<u64>();
            (st.idx.len() as u64, bytes, st.loose)
        };
        if loose {
            self.walk_loose(&mut |c, _| {
                chunks += u64::from(!self.packed(&c.id));
                bytes += c.size;
                Ok(())
            })?;
        }
        Ok((chunks, bytes))
    }

    fn packed(&self, id: &Id) -> bool {
        self.read().idx.contains_key(id)
    }

    /// Ruft `f` für jeden gespeicherten Block auf.
    pub fn walk(&self, mut f: impl FnMut(ChunkInfo) -> Result<()>) -> Result<()> {
        let (list, times, loose) = {
            let st = self.read();
            let modified = |p: &Pack| fs::metadata(self.pack_file(&p.id, "pack")).and_then(|m| m.modified());
            let times: Vec<_> = st.packs.iter().map(|p| modified(p).unwrap_or_else(|_| SystemTime::now())).collect();
            (st.idx.iter().map(|(id, l)| (*id, *l)).collect::<Vec<_>>(), times, st.loose)
        };
        for (id, l) in list {
            f(ChunkInfo { id, size: l.len.into(), modified: times[l.pack as usize] })?;
        }
        if !loose {
            return Ok(());
        }
        self.walk_loose(&mut |c, _| if self.packed(&c.id) { Ok(()) } else { f(c) })
    }

    fn walk_loose(&self, f: &mut dyn FnMut(ChunkInfo, &Path) -> Result<()>) -> Result<()> {
        files(&self.dir.join("chunks"), &mut |e| {
            let Some(id) = e.file_name().to_str().and_then(|n| n.parse().ok()) else {
                remove_old_temp(e);
                return Ok(());
            };
            let Ok(m) = e.metadata() else { return Ok(()) };
            f(ChunkInfo { id, size: m.len(), modified: m.modified()? }, &e.path())
        })
    }

    // ---------- Entfernen ----------

    /// Entfernt einen Block. In einem Pack verschwindet nur der Eintrag, den
    /// Platz gibt `compact` frei.
    pub fn delete(&self, id: &Id) -> Result<()> {
        let mut guard = self.write();
        let st = &mut *guard;
        let Entry::Occupied(e) = st.idx.entry(*id) else {
            drop(guard);
            return Ok(fs::remove_file(self.loose_file(id))?);
        };
        let pack = e.get().pack;
        if let Some(o) = st.open.as_mut().filter(|o| o.pack == pack) {
            o.entries.retain(|x| x.0 != *id);
        } else {
            // auch auf der Platte vergessen, sonst ist er nach einem Neustart da
            let p = self.pack_file(&st.packs[pack as usize].id, "idx");
            let mut entries = read_idx(&p)?;
            entries.retain(|x| x.0 != *id);
            write_idx(&p, &entries)?;
        }
        e.remove();
        Ok(())
    }

    /// Nimmt einen beschädigten Block heraus, damit ihn die nächste Sicherung
    /// neu hochlädt. Der Rest bleibt zur Untersuchung in `quarantine`.
    pub fn quarantine(&self, id: &Id) -> Result<()> {
        let dir = self.dir.join("quarantine");
        mkdir(&dir, true)?;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_secs();
        let to = dir.join(format!("{id}.{now}"));
        if !self.packed(id) {
            return Ok(fs::rename(self.loose_file(id), to)?);
        }
        if let Ok(b) = self.blob(id, 0) {
            let _ = write_durable(&to, &b);
        }
        self.delete(id)
    }

    /// Entfernt, was keine Sicherung mehr braucht. `live` sind alle benötigten
    /// Blöcke. Was jünger ist als `cutoff`, bleibt: Es kann zu einer laufenden
    /// Sicherung gehören.
    ///
    /// Ein Block verschwindet erst von seiner alten Stelle, wenn er an der
    /// neuen sicher auf der Platte ist.
    pub fn compact(&self, live: &HashSet<Id>, cutoff: SystemTime) -> Result<CompactStats> {
        let mut r = CompactStats::default();
        self.seal()?;
        self.compact_loose(live, cutoff, &mut r)?;
        self.compact_packs(live, cutoff, &mut r)?;
        self.seal()?;
        (r.chunks, r.bytes) = self.stats()?;
        Ok(r)
    }

    fn compact_loose(&self, live: &HashSet<Id>, cutoff: SystemTime, r: &mut CompactStats) -> Result<()> {
        if !self.read().loose {
            return Ok(());
        }
        // schon in einem Pack, aber noch nicht sicher auf der Platte
        let (mut pending, mut size) = (vec![], 0);
        let commit = |pending: &mut Vec<PathBuf>| -> Result<()> {
            self.flush()?;
            pending.drain(..).for_each(|p| _ = fs::remove_file(p));
            Ok(())
        };
        self.walk_loose(&mut |c, p| {
            let packed = self.packed(&c.id);
            if packed || c.size < MIN_BLOB as u64 || (!live.contains(&c.id) && c.modified < cutoff) {
                if packed {
                    pending.push(p.to_owned());
                } else if fs::remove_file(p).is_ok() {
                    r.freed += c.size;
                }
                return Ok(());
            }
            // nicht lesbar: bleibt liegen, darum kümmert sich die Prüfung
            let Ok(b) = fs::read(p) else { return Ok(()) };
            self.append(c.id, [vec![0; REC], b].concat(), false)?;
            r.migrated += 1;
            pending.push(p.to_owned());
            size += c.size;
            if size >= self.pack_size {
                size = 0;
                commit(&mut pending)?;
            }
            Ok(())
        })?;
        commit(&mut pending)?;
        // leere Ordner entfernen, damit `has` dort nicht mehr sucht
        let root = self.dir.join("chunks");
        let subdirs = |p: &Path| fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir());
        for a in subdirs(&root) {
            subdirs(&a).for_each(|b| _ = fs::remove_dir(b));
            let _ = fs::remove_dir(a);
        }
        self.write().loose = has_entries(&root);
        Ok(())
    }

    fn compact_packs(&self, live: &HashSet<Id>, cutoff: SystemTime, r: &mut CompactStats) -> Result<()> {
        #[derive(Default, Clone)]
        struct Use {
            bytes: u64,
            live: Vec<Id>,
            dead: Vec<Id>,
        }
        let (packs, used) = {
            let st = self.read();
            let mut used = vec![Use::default(); st.packs.len()];
            for (id, l) in &st.idx {
                let u = &mut used[l.pack as usize];
                if live.contains(id) {
                    u.bytes += REC as u64 + u64::from(l.len);
                    u.live.push(*id);
                } else {
                    u.dead.push(*id);
                }
            }
            (st.packs.iter().map(|p| (p.id, p.size, p.state == PackState::Done)).collect::<Vec<_>>(), used)
        };
        for (n, ((id, size, done), u)) in packs.into_iter().zip(used).enumerate() {
            let path = self.pack_file(&id, "pack");
            if !done || !fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| t < cutoff) {
                continue;
            }
            let dead = size.saturating_sub(PACK.len() as u64 + u.bytes);
            if !u.live.is_empty() && dead * 100 < REPACK_DEAD * size {
                continue;
            }
            for c in &u.live {
                self.append(*c, self.blob(c, REC)?, true)?;
                r.repacked += 1;
            }
            if !u.live.is_empty() {
                self.flush()?;
            }
            {
                let mut st = self.write();
                for c in &u.dead {
                    if st.idx.get(c).is_some_and(|l| l.pack as usize == n) {
                        st.idx.remove(c);
                    }
                }
                st.packs[n].state = PackState::Gone;
            }
            // Zuerst das Verzeichnis. Unter Windows lässt sich ein Pack nicht
            // löschen, solange jemand daraus liest. Dann räumt es ein späterer
            // Lauf weg.
            let _ = fs::remove_file(self.pack_file(&id, "idx"));
            for _ in 0..5 {
                match fs::remove_file(&path) {
                    Err(e) if e.kind() != NotFound => std::thread::sleep(Duration::from_millis(200)),
                    _ => {
                        r.freed += size.saturating_sub(u.bytes);
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
