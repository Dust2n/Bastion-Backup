//! Die Exportdatei (`*.bastion`). Aufbau siehe `internal/bundle/bundle.go`.

use crate::model::{Id, Info, Node, Snapshot};
use anyhow::{Context, Result, bail, ensure};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::FileExt;
use std::sync::Mutex;

const MAGIC: &[u8; 16] = b"BASTION-EXPORT-1";
const END: &[u8; 16] = b"BASTION-EXPORT-E";
const TAG: usize = 16;
const OVERHEAD: usize = NONCE_LEN + TAG;
const HEAD: usize = 16 + 16 + 32 + OVERHEAD;
const TAIL: usize = 16 + 16;
const REC: usize = 4 + 32;
const MAX_CHUNK: usize = 17 << 20;
const MAX_PART: u64 = 4 << 30;
const MAX_PLAIN: usize = 64 << 20;
const DAMAGED: &str = "Exportdatei beschädigt";
const INCOMPLETE: &str = "Exportdatei ist unvollständig (Kopieren abgebrochen?)";

fn key(k: &[u8]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, k).expect("Schlüssel hat 32 Byte"))
}

fn pass_key(pass: &str, salt: &[u8]) -> Result<LessSafeKey> {
    let mut k = [0; 32];
    scrypt::scrypt(pass.as_bytes(), salt, &scrypt::Params::new(16, 8, 1)?, &mut k)?;
    Ok(key(&k))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    SystemRandom::new().fill(&mut b).ok().context("Zufallszahlen nicht verfügbar")?;
    Ok(b)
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

pub struct Writer {
    key: LessSafeKey,
    inner: Mutex<Inner>,
}

struct Inner {
    f: File,
    off: u64,
    nonce: u64,
    seen: HashSet<Id>,
    order: Vec<u8>,
}

impl Inner {
    fn write(&mut self, b: &[u8]) -> Result<()> {
        self.f.write_all(b).context("Exportdatei schreiben")?;
        self.off += b.len() as u64;
        Ok(())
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

impl Writer {
    pub fn new(f: File, pass: &str, info: &Info) -> Result<Self> {
        ensure!(pass.chars().count() >= 12, "das Passwort braucht mindestens 12 Zeichen");
        let (salt, file_key, n) = (random::<16>()?, random::<32>()?, random::<NONCE_LEN>()?);
        let mut sealed = file_key.to_vec();
        pass_key(pass, &salt)?
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(n), Aad::from(b"key"), &mut sealed)
            .ok()
            .context("Verschlüsseln")?;
        let key = key(&file_key);
        let mut inner = Inner { f, off: 0, nonce: 0, seen: HashSet::new(), order: vec![] };
        inner.write(&[&MAGIC[..], &salt, &n, &sealed].concat())?;
        inner.part(&key, serde_json::to_vec(info)?, "info")?;
        Ok(Self { key, inner: Mutex::new(inner) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("ein anderer Arbeiter ist abgestürzt")
    }

    /// Meldet einen Block an. `false`: Er ist schon in der Datei.
    pub fn claim(&self, id: Id) -> bool {
        self.lock().seen.insert(id)
    }

    /// Schreibt einen angemeldeten Block und liefert seine Größe in der Datei.
    pub fn put(&self, p: &mut Packer, id: Id, plain: &[u8]) -> Result<usize> {
        const START: usize = REC + NONCE_LEN;
        p.buf.resize(START + zstd::zstd_safe::compress_bound(plain.len()) + TAG, 0);
        let z = p.z.compress_to_buffer(plain, &mut p.buf[START..])?;
        let end = START + z;
        ensure!(z + OVERHEAD <= MAX_CHUNK, "Datenblock {id} ist zu groß");
        let nonce = self.lock().nonce();
        let tag = self
            .key
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(chunk_role(&id)), &mut p.buf[START..end])
            .ok()
            .context("Verschlüsseln")?;
        let len = (z + OVERHEAD) as u32;
        p.buf[..4].copy_from_slice(&len.to_be_bytes());
        p.buf[4..REC].copy_from_slice(&id.0);
        p.buf[REC..START].copy_from_slice(&nonce);
        p.buf[end..end + TAG].copy_from_slice(tag.as_ref());

        let mut w = self.lock();
        let off = w.off + REC as u64;
        w.write(&p.buf[..end + TAG])?;
        w.order.extend_from_slice(&id.0);
        w.order.extend_from_slice(&off.to_be_bytes());
        w.order.extend_from_slice(&len.to_be_bytes());
        Ok(z)
    }

    /// Schließt die Datei ab. Ohne das nimmt sie kein Programm an.
    pub fn finish(self, s: &Snapshot) -> Result<()> {
        let mut w = self.inner.into_inner().expect("ein anderer Arbeiter ist abgestürzt");
        w.write(&[0; 4])?;
        let snapshot = w.off;
        w.part(&self.key, serde_json::to_vec(s)?, "snapshot")?;
        let index = w.off;
        let order = std::mem::take(&mut w.order);
        w.part(&self.key, order, "index")?;
        w.write(&[&snapshot.to_be_bytes()[..], &index.to_be_bytes(), END].concat())?;
        w.f.sync_all().context("Exportdatei schreiben")
    }
}

// ---------- Lesen ----------

pub struct Reader {
    pub snapshot: Snapshot,
    f: File,
    key: LessSafeKey,
    index: HashMap<Id, (u64, u32)>,
}

fn array<const N: usize>(b: &[u8]) -> [u8; N] {
    b.try_into().expect("Länge steht fest")
}

/// Liest einen Abschnitt und liefert auch die Stelle dahinter.
fn part(f: &File, k: &LessSafeKey, off: u64, role: &str, limit: u64) -> Result<(Vec<u8>, u64)> {
    let mut n = [0; 8];
    f.read_exact_at(&mut n, off).context(INCOMPLETE)?;
    let n = u64::from_be_bytes(n);
    // die Länge ist noch nicht geprüft: nicht mehr Speicher holen, als da ist
    let left = f.metadata()?.len().saturating_sub(off + 8);
    ensure!(n <= limit, DAMAGED);
    ensure!(n <= left, INCOMPLETE);
    let mut b = vec![0; n as usize];
    f.read_exact_at(&mut b, off + 8).context(INCOMPLETE)?;
    let len = open(k, &mut b, role.as_bytes())?.len();
    b.copy_within(NONCE_LEN..NONCE_LEN + len, 0);
    b.truncate(len);
    Ok((b, off + 8 + n))
}

impl Reader {
    pub fn open(path: &str, pass: &str) -> Result<Self> {
        let f = File::open(path).with_context(|| path.to_owned())?;
        let mut head = [0; HEAD];
        ensure!(f.read_exact_at(&mut head, 0).is_ok() && head.starts_with(MAGIC), "keine Bastion-Exportdatei");
        let (salt, sealed) = head[16..].split_at_mut(16);
        let k = key(open(&pass_key(pass, salt)?, sealed, b"key").ok().context("Passwort falsch")?);
        part(&f, &k, HEAD as u64, "info", 1 << 20)?;

        let size = f.metadata()?.len();
        let mut tail = [0; TAIL];
        ensure!(size > TAIL as u64 && f.read_exact_at(&mut tail, size - TAIL as u64).is_ok() && tail.ends_with(END), INCOMPLETE);
        let (snap, _) = part(&f, &k, u64::from_be_bytes(array(&tail[..8])), "snapshot", MAX_PART)?;
        let (idx, _) = part(&f, &k, u64::from_be_bytes(array(&tail[8..16])), "index", MAX_PART)?;
        let index = idx
            .chunks_exact(44)
            .map(|e| (Id(array(&e[..32])), (u64::from_be_bytes(array(&e[32..40])), u32::from_be_bytes(array(&e[40..])))))
            .collect();
        Ok(Self { snapshot: serde_json::from_slice(&snap)?, f, key: k, index })
    }

    /// Inhalt eines Blocks.
    pub fn get(&self, id: &Id) -> Result<Vec<u8>> {
        let Some(&(off, n)) = self.index.get(id) else { bail!("Datenblock {id} fehlt") };
        ensure!(n as usize <= MAX_CHUNK, DAMAGED);
        let mut b = vec![0; n as usize];
        self.f.read_exact_at(&mut b, off).context(INCOMPLETE)?;
        let z = open(&self.key, &mut b, &chunk_role(id))?;
        let size = match zstd::zstd_safe::get_frame_content_size(z) {
            Ok(Some(n)) => usize::try_from(n)?,
            _ => MAX_PLAIN,
        };
        ensure!(size <= MAX_PLAIN, DAMAGED);
        zstd::bulk::decompress(z, size).context(DAMAGED)
    }

    /// Ruft `f` für jeden Eintrag eines Verzeichnisbaums auf.
    pub fn tree(&self, ids: &[Id], mut f: impl FnMut(Node) -> Result<()>) -> Result<()> {
        let r = BufReader::with_capacity(1 << 20, ChunkReader { r: self, ids: ids.iter(), cur: io::Cursor::new(vec![]) });
        for n in serde_json::Deserializer::from_reader(r).into_iter::<Node>() {
            f(n.context("Verzeichnisbaum lesen")?)?;
        }
        Ok(())
    }

    /// Liest alles einmal und vergleicht die Prüfsummen.
    pub fn verify(&self) -> Result<usize> {
        let mut need = HashSet::new();
        for v in &self.snapshot.volumes {
            need.extend(&v.tree);
            self.tree(&v.tree, |n| {
                need.extend(n.chunks);
                Ok(())
            })?;
        }
        for id in &need {
            ensure!(Id::of(&self.get(id)?) == *id, "Datenblock {id}: Prüfsumme falsch");
        }
        Ok(need.len())
    }
}

struct ChunkReader<'a> {
    r: &'a Reader,
    ids: std::slice::Iter<'a, Id>,
    cur: io::Cursor<Vec<u8>>,
}

impl Read for ChunkReader<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.cur.read(b)?;
            if n > 0 || b.is_empty() {
                return Ok(n);
            }
            let Some(id) = self.ids.next() else { return Ok(0) };
            self.cur = io::Cursor::new(self.r.get(id).map_err(io::Error::other)?);
        }
    }
}
