//! Die Exportdatei (`*.bastion`): ein Backup mit allen Daten in einer
//! verschlüsselten Datei. Aufbau der Reihe nach:
//!
//! - Kopf: Kennung, Salz für scrypt, verschlüsselter Dateischlüssel
//! - `Info` als JSON, damit ein Leser früh weiß, was drin ist
//! - Blöcke: Länge, Kennung, komprimierte Daten; Länge 0 beendet die Liste
//! - Beschreibung des Backups als JSON
//! - Verzeichnis: Kennung, Position und Länge jedes Blocks
//! - Ende: Positionen von Beschreibung und Verzeichnis, Endmarke
//!
//! Geschrieben und importiert wird am Stück, eine Wiederherstellung liest
//! einzelne Blöcke über das Verzeichnis. Alles außer dem Kopf ist mit
//! AES-256-GCM unter einem eigenen Zufallsschlüssel versiegelt.

use crate::model::{ChunkReader, Id, Info, Node, Snapshot, read_tree};
use crate::store::read_at;
use crate::{decompress, key, random};
use anyhow::{Context, Result, anyhow, bail, ensure};
use ring::aead::{Aad, LessSafeKey, NONCE_LEN, Nonce};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

/// Wer die Datei findet, kann in Ruhe Passwörter probieren. Ein leeres
/// Passwort heißt: Jeder darf sie lesen.
pub const MIN_PASS: usize = 12;

const MAGIC: &[u8; 16] = b"BASTION-EXPORT-1";
const END: &[u8; 16] = b"BASTION-EXPORT-E";
const TAG: usize = 16;
const OVERHEAD: usize = NONCE_LEN + TAG;
const HEAD: usize = 16 + 16 + 32 + OVERHEAD;
const TAIL: usize = 16 + 16;
const REC: usize = 4 + 32;
const MAX_CHUNK: usize = 17 << 20;
const MAX_PART: u64 = 4 << 30;
/// Ab hier könnte die Grenze eines FAT32-Datenträgers der Grund sein.
const FAT32: u64 = 0xfc00_0000;
const DAMAGED: &str = "Exportdatei beschädigt";
const INCOMPLETE: &str = "Exportdatei ist unvollständig (Kopieren abgebrochen?)";

fn pass_key(pass: &str, salt: &[u8]) -> Result<LessSafeKey> {
    let mut k = [0; 32];
    scrypt::scrypt(pass.as_bytes(), salt, &scrypt::Params::new(16, 8, 1)?, &mut k)?;
    Ok(key(&k))
}

fn chunk_role(id: &Id) -> [u8; 37] {
    let mut r = [0; 37];
    r[..5].copy_from_slice(b"chunk");
    r[5..].copy_from_slice(&id.0);
    r
}

/// Entschlüsselt in `b` und liefert den Klartext darin.
fn open<'a>(k: &LessSafeKey, b: &'a mut [u8], role: &[u8]) -> Result<&'a mut [u8]> {
    let (nonce, data) = b.split_first_chunk_mut::<NONCE_LEN>().context(DAMAGED)?;
    k.open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(role), data).ok().context(DAMAGED)
}

// ---------- Schreiben ----------

/// Salz, Schlüssel und Kopf einer Datei. Wer sie behält, kann dieselbe Datei
/// noch einmal schreiben, zum Beispiel ab der Stelle, an der ein Download
/// abbrach. Der Inhalt muss dafür derselbe sein.
pub struct Seal {
    head: Vec<u8>,
    key: [u8; 32],
}

impl Seal {
    pub fn new(pass: &str) -> Result<Self> {
        ensure!(pass.is_empty() || pass.chars().count() >= MIN_PASS, "das Passwort braucht mindestens {MIN_PASS} Zeichen");
        let (salt, key, n) = (random::<16>()?, random::<32>()?, random::<NONCE_LEN>()?);
        let mut sealed = key.to_vec();
        pass_key(pass, &salt)?
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(n), Aad::from(b"key"), &mut sealed)
            .ok()
            .context("Verschlüsseln")?;
        Ok(Self { head: [&MAGIC[..], &salt, &n, &sealed].concat(), key })
    }
}

pub struct Writer<W> {
    key: LessSafeKey,
    inner: Mutex<Inner<W>>,
}

struct Inner<W> {
    f: W,
    off: u64,
    /// Was davor liegt, hat der Empfänger schon.
    from: u64,
    nonce: u64,
    seen: HashSet<Id>,
    order: Vec<u8>,
}

impl<W: Write> Inner<W> {
    fn write(&mut self, b: &[u8]) -> Result<()> {
        let have = self.from.saturating_sub(self.off).min(b.len() as u64) as usize;
        let r = self.f.write_all(&b[have..]);
        self.off += b.len() as u64;
        r.with_context(|| match self.off {
            FAT32..=0x1_0400_0000 => "Exportdatei schreiben. Der Datenträger ist vermutlich mit FAT32 formatiert, das keine Dateien über 4 GB erlaubt. Bitte NTFS oder exFAT verwenden",
            _ => "Exportdatei schreiben",
        })
    }

    /// Trägt einen Block ab `off` in das Verzeichnis ein.
    fn list(&mut self, id: &Id, off: u64, len: u32) {
        self.order.extend_from_slice(&id.0);
        self.order.extend_from_slice(&(off + REC as u64).to_be_bytes());
        self.order.extend_from_slice(&len.to_be_bytes());
    }

    /// Der Schlüssel gilt nur für diese Datei, deshalb genügt ein Zähler.
    fn nonce(&mut self) -> [u8; NONCE_LEN] {
        self.nonce += 1;
        let mut n = [0; NONCE_LEN];
        n[4..].copy_from_slice(&self.nonce.to_be_bytes());
        n
    }

    fn part(&mut self, k: &LessSafeKey, mut b: Vec<u8>, role: &str) -> Result<()> {
        let n = self.nonce();
        k.seal_in_place_append_tag(Nonce::assume_unique_for_key(n), Aad::from(role.as_bytes()), &mut b).ok().context("Verschlüsseln")?;
        self.write(&((NONCE_LEN + b.len()) as u64).to_be_bytes())?;
        self.write(&n)?;
        self.write(&b)
    }
}

/// Verdichtet und verschlüsselt Blöcke, je Arbeiter einer.
pub struct Packer {
    z: zstd::bulk::Compressor<'static>,
    buf: Vec<u8>,
}

impl Packer {
    pub fn new() -> Result<Self> {
        Ok(Self { z: zstd::bulk::Compressor::new(3)?, buf: vec![] })
    }
}

const START: usize = REC + NONCE_LEN;

impl<W: Write> Writer<W> {
    pub fn new(f: W, pass: &str, info: &Info) -> Result<Self> {
        Self::sealed(f, &Seal::new(pass)?, info, 0)
    }

    /// Schreibt erst ab der Stelle `from`, alles davor zählt nur mit.
    pub fn sealed(f: W, seal: &Seal, info: &Info, from: u64) -> Result<Self> {
        let key = key(&seal.key);
        let mut inner = Inner { f, off: 0, from, nonce: 0, seen: HashSet::new(), order: vec![] };
        inner.write(&seal.head)?;
        inner.part(&key, serde_json::to_vec(info)?, "info")?;
        Ok(Self { key, inner: Mutex::new(inner) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<W>> {
        self.inner.lock().expect("ein anderer Arbeiter ist abgestürzt")
    }

    /// Meldet einen Block an. `false`: Er ist schon in der Datei.
    pub fn claim(&self, id: Id) -> bool {
        self.lock().seen.insert(id)
    }

    /// Schreibt einen angemeldeten Block und liefert seine Größe in der Datei.
    pub fn put(&self, p: &mut Packer, id: Id, plain: &[u8]) -> Result<usize> {
        p.buf.resize(START + zstd::zstd_safe::compress_bound(plain.len()) + TAG, 0);
        let z = p.z.compress_to_buffer(plain, &mut p.buf[START..])?;
        self.seal(id, &mut p.buf, z)?;
        Ok(z)
    }

    /// Wie `put`, für einen schon verdichteten Block.
    pub fn put_compressed(&self, id: Id, z: &[u8]) -> Result<()> {
        let mut b = Vec::with_capacity(START + z.len() + TAG);
        b.resize(START, 0);
        b.extend_from_slice(z);
        b.resize(START + z.len() + TAG, 0);
        self.seal(id, &mut b, z.len())
    }

    /// Verschlüsselt `z` Byte ab `START` und schreibt sie.
    fn seal(&self, id: Id, buf: &mut [u8], z: usize) -> Result<()> {
        let end = START + z;
        ensure!(z + OVERHEAD <= MAX_CHUNK, "Datenblock {id} ist zu groß");
        let nonce = self.lock().nonce();
        let tag = self
            .key
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(chunk_role(&id)), &mut buf[START..end])
            .ok()
            .context("Verschlüsseln")?;
        let len = (z + OVERHEAD) as u32;
        buf[..4].copy_from_slice(&len.to_be_bytes());
        buf[4..REC].copy_from_slice(&id.0);
        buf[REC..START].copy_from_slice(&nonce);
        buf[end..end + TAG].copy_from_slice(tag.as_ref());

        let mut w = self.lock();
        let off = w.off;
        w.write(&buf[..end + TAG])?;
        w.list(&id, off, len);
        Ok(())
    }

    /// Zählt einen Block mit `z` verdichteten Byte mit, ohne ihn zu schreiben.
    pub fn skip(&self, id: &Id, z: u64) {
        let (mut w, len) = (self.lock(), z + OVERHEAD as u64);
        w.nonce();
        let off = w.off;
        w.off += REC as u64 + len;
        w.list(id, off, len as u32);
    }

    /// Liegt ein Block dieser Größe als Nächstes ganz vor `from`?
    pub fn has(&self, z: u64) -> bool {
        let w = self.lock();
        w.off + (REC + OVERHEAD) as u64 + z <= w.from
    }

    /// Bisher geschriebene Byte.
    pub fn size(&self) -> u64 {
        self.lock().off
    }

    /// Schließt die Datei ab. Ohne das nimmt sie kein Programm an.
    pub fn finish(self, s: &Snapshot) -> Result<W> {
        self.close(s).map(|x| x.0)
    }

    /// Wie `finish`, mit der Größe der Datei.
    pub fn close(self, s: &Snapshot) -> Result<(W, u64)> {
        let mut w = self.inner.into_inner().expect("ein anderer Arbeiter ist abgestürzt");
        w.write(&[0; 4])?;
        let snapshot = w.off;
        w.part(&self.key, serde_json::to_vec(s)?, "snapshot")?;
        let index = w.off;
        let order = std::mem::take(&mut w.order);
        w.part(&self.key, order, "index")?;
        w.write(&[&snapshot.to_be_bytes()[..], &index.to_be_bytes(), END].concat())?;
        w.f.flush().context("Exportdatei schreiben")?;
        Ok((w.f, w.off))
    }
}

// ---------- Lesen ----------

pub struct Reader {
    pub info: Info,
    pub snapshot: Snapshot,
    f: File,
    key: LessSafeKey,
    index: HashMap<Id, (u64, u32)>,
}

fn array<const N: usize>(b: &[u8]) -> [u8; N] {
    b.try_into().expect("Länge steht fest")
}

/// Liest genau so viel, wie in `b` passt.
fn fill(r: &mut impl Read, b: &mut [u8]) -> Result<()> {
    r.read_exact(b).map_err(ended)
}

fn ended(e: io::Error) -> anyhow::Error {
    if e.kind() == ErrorKind::UnexpectedEof { anyhow!(INCOMPLETE) } else { e.into() }
}

fn part(r: &mut impl Read, k: &LessSafeKey, role: &str, limit: u64) -> Result<Vec<u8>> {
    let mut n = [0; 8];
    fill(r, &mut n)?;
    let n = u64::from_be_bytes(n);
    ensure!(n <= limit, DAMAGED);
    // Die Länge ist noch nicht geprüft: Speicher wächst nur mit dem, was da ist
    let mut b = vec![];
    ensure!(r.take(n).read_to_end(&mut b)? as u64 == n, INCOMPLETE);
    let len = open(k, &mut b, role.as_bytes())?.len();
    b.copy_within(NONCE_LEN..NONCE_LEN + len, 0);
    b.truncate(len);
    Ok(b)
}

/// Beginnt die Datei wie eine Exportdatei?
pub fn is_bundle(mut r: impl Read) -> bool {
    let mut b = [0; MAGIC.len()];
    r.read_exact(&mut b).is_ok() && &b == MAGIC
}

/// Ist die Datei ohne Passwort lesbar?
pub fn is_public(path: impl AsRef<Path>) -> bool {
    File::open(path).is_ok_and(|mut f| begin(&mut f, "").is_ok())
}

/// Liest den Anfang einer Exportdatei.
fn begin(r: &mut impl Read, pass: &str) -> Result<(LessSafeKey, Info)> {
    let mut head = [0; HEAD];
    ensure!(fill(r, &mut head).is_ok() && head.starts_with(MAGIC), "keine Bastion-Exportdatei");
    let (salt, sealed) = head[16..].split_at_mut(16);
    let k = key(open(&pass_key(pass, salt)?, sealed, b"key").ok().context("Passwort falsch")?);
    let info = part(r, &k, "info", 1 << 20)?;
    Ok((k, serde_json::from_slice(&info).context(DAMAGED)?))
}

/// Liest eine Exportdatei vom Anfang bis zum Ende, zum Beispiel beim Hochladen.
pub struct Scanner<R> {
    pub info: Info,
    r: R,
    key: LessSafeKey,
}

impl<R: Read> Scanner<R> {
    pub fn new(mut r: R, pass: &str) -> Result<Self> {
        let (key, info) = begin(&mut r, pass)?;
        Ok(Self { info, r, key })
    }

    /// Ruft `f` mit jedem verdichteten Block auf und liefert die Sicherung.
    pub fn chunks(mut self, mut f: impl FnMut(Id, &[u8]) -> Result<()>) -> Result<Snapshot> {
        let mut buf = vec![];
        loop {
            let mut n = [0; 4];
            fill(&mut self.r, &mut n)?;
            let n = u32::from_be_bytes(n) as usize;
            if n == 0 {
                break;
            }
            ensure!(n <= MAX_CHUNK, DAMAGED);
            let mut id = Id([0; 32]);
            fill(&mut self.r, &mut id.0)?;
            buf.resize(n, 0);
            fill(&mut self.r, &mut buf)?;
            f(id, open(&self.key, &mut buf, &chunk_role(&id))?)?;
        }
        let snap = part(&mut self.r, &self.key, "snapshot", MAX_PART)?;
        // Auch der Rest muss da sein, sonst ließe sich die Datei ohne Server
        // nicht zurückspielen
        part(&mut self.r, &self.key, "index", MAX_PART)?;
        let mut tail = [0; TAIL];
        fill(&mut self.r, &mut tail)?;
        ensure!(tail.ends_with(END), INCOMPLETE);
        serde_json::from_slice(&snap).context(DAMAGED)
    }
}

impl Reader {
    pub fn open(path: &str, pass: &str) -> Result<Self> {
        let mut f = File::open(path).with_context(|| path.to_owned())?;
        let (k, info) = begin(&mut f, pass)?;
        let size = f.metadata()?.len();
        let mut tail = [0; TAIL];
        ensure!(size > TAIL as u64 && read_at(&f, &mut tail, size - TAIL as u64).is_ok() && tail.ends_with(END), INCOMPLETE);
        let mut at = |off: &[u8], role| {
            f.seek(SeekFrom::Start(u64::from_be_bytes(array(off))))?;
            part(&mut f, &k, role, MAX_PART)
        };
        let (snap, idx) = (at(&tail[..8], "snapshot")?, at(&tail[8..16], "index")?);
        let index = idx
            .as_chunks::<44>()
            .0
            .iter()
            .map(|e| (Id(array(&e[..32])), (u64::from_be_bytes(array(&e[32..40])), u32::from_be_bytes(array(&e[40..])))))
            .collect();
        Ok(Self { info, snapshot: serde_json::from_slice(&snap)?, f, key: k, index })
    }

    /// Inhalt eines Blocks.
    pub fn get(&self, id: &Id) -> Result<Vec<u8>> {
        let Some(&(off, n)) = self.index.get(id) else { bail!("Datenblock {id} fehlt") };
        ensure!(n as usize <= MAX_CHUNK, DAMAGED);
        let mut b = vec![0; n as usize];
        read_at(&self.f, &mut b, off).context(INCOMPLETE)?;
        let z = open(&self.key, &mut b, &chunk_role(id))?;
        decompress(z).context(DAMAGED)
    }

    /// Ruft `f` für jeden Eintrag eines Verzeichnisbaums auf.
    pub fn tree(&self, ids: &[Id], f: impl FnMut(Node) -> Result<()>) -> Result<()> {
        read_tree(ChunkReader::new(ids, |id| self.get(id)), f)
    }

    /// Liest alles einmal und vergleicht die Prüfsummen. `step` bekommt den
    /// Stand in Prozent.
    pub fn verify(&self, mut step: impl FnMut(f64)) -> Result<usize> {
        let mut need = HashSet::new();
        self.snapshot.refs(|id| self.get(id), |id| _ = need.insert(id))?;
        // In der Reihenfolge der Datei, sonst springt eine Festplatte hin und her
        let mut need: Vec<_> = need.into_iter().collect();
        need.sort_unstable_by_key(|id| self.index.get(id).map(|i| i.0));
        for (n, id) in need.iter().enumerate() {
            step(n as f64 * 100.0 / need.len() as f64);
            ensure!(Id::of(&self.get(id)?) == *id, "Datenblock {id}: Prüfsumme falsch");
        }
        Ok(need.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_back_and_forth() {
        let (a, b) = (b"erster Block".repeat(90), b"zweiter".to_vec());
        let info = Info { snapshot_id: "s1".into(), hostname: "pc:1".into(), bytes: 7, ..Info::default() };
        let w = Writer::new(vec![], "geheimes Passwort", &info).unwrap();
        for x in [&a, &b] {
            assert!(w.claim(Id::of(x)));
            w.put_compressed(Id::of(x), &zstd::bulk::compress(x, 3).unwrap()).unwrap();
        }
        let file = w.finish(&Snapshot { id: "s1".into(), ..Snapshot::default() }).unwrap();

        let read = |file: &[u8]| -> Result<(Vec<Vec<u8>>, String)> {
            let (s, mut out) = (Scanner::new(file, "geheimes Passwort")?, vec![]);
            assert_eq!((&*s.info.snapshot_id, s.info.bytes), ("s1", 7));
            let snap = s.chunks(|id, z| {
                out.push(decompress(z)?);
                ensure!(Id::of(&out[out.len() - 1]) == id);
                Ok(())
            })?;
            Ok((out, snap.id))
        };
        assert_eq!(read(&file).unwrap(), (vec![a, b], "s1".into()));
        assert!(Scanner::new(&file[..], "falsches Passwort").err().unwrap().to_string().contains("Passwort"));
        for cut in [HEAD + 20, file.len() / 2, file.len() - 1] {
            assert_eq!(read(&file[..cut]).unwrap_err().to_string(), INCOMPLETE, "{cut}");
        }
        let mut bad = file;
        let at = bad.len() - 200;
        bad[at] ^= 1;
        assert!(read(&bad).is_err());
    }

    #[test]
    fn same_file_from_anywhere() {
        let blocks: Vec<_> = (0..4u8).map(|i| (Id::of(&[i]), zstd::bulk::compress(&[i; 99], 3).unwrap())).collect();
        let (seal, info) = (Seal::new("geheimes Passwort").unwrap(), Info::default());
        let out = Writer::sealed(io::sink(), &seal, &info, 0).unwrap();
        blocks.iter().for_each(|(id, z)| out.skip(id, z.len() as u64));
        let size = out.close(&Snapshot::default()).unwrap().1;
        let from = |from: u64| {
            let out = Writer::sealed(vec![], &seal, &info, from).unwrap();
            let mut skipped = 0;
            for (id, z) in &blocks {
                if out.has(z.len() as u64) {
                    out.skip(id, z.len() as u64);
                    skipped += 1;
                } else {
                    out.put_compressed(*id, z).unwrap();
                }
            }
            (out.finish(&Snapshot::default()).unwrap(), skipped)
        };
        let (all, skipped) = from(0);
        assert_eq!((all.len() as u64, skipped), (size, 0));
        assert!(Scanner::new(&all[..], "geheimes Passwort").unwrap().chunks(|_, _| Ok(())).is_ok());
        for at in 0..=all.len() {
            assert!(from(at as u64).0 == all[at..], "{at}");
        }
        assert_eq!(from(size - 1).1, 4);
    }

    #[test]
    fn without_password() {
        let file = |pass| Writer::new(vec![], pass, &Info::default())?.finish(&Snapshot::default());
        assert!(file("zu kurz").is_err());
        assert!(Scanner::new(&file("").unwrap()[..], "").unwrap().chunks(|_, _| Ok(())).is_ok());
        assert!(Scanner::new(&file("geheimes Passwort").unwrap()[..], "").is_err());
    }
}
