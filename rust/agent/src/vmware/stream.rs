//! Liest Platten vom Host, immer der Reihe nach.
//!
//! Ein Export kommt als „stream-optimized VMDK“: Kopf, dann die belegten
//! Stücke, jedes für sich verdichtet und mit seiner Stelle versehen. Was
//! fehlt, ist leer.

use crate::vm::DiskReader;
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress};
use std::io::{self, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread::sleep;
use std::time::Duration;

const SECTOR: u64 = 512;

pub type Body = Box<dyn Read>;

fn u32_at(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]).into()
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u32_at(b, at) | (u32_at(b, at + 4) << 32)
}

struct Counted {
    r: Body,
    n: Arc<AtomicU64>,
}

impl Read for Counted {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.r.read(b)?;
        self.n.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

struct Grain {
    start: u64,
    data: Vec<u8>,
}

struct Stream {
    r: BufReader<Counted>,
    grain: u64,
    size: u64,
    next: u64,
}

fn skip(r: &mut impl Read, n: u64) -> io::Result<()> {
    if io::copy(&mut r.take(n), &mut io::sink())? < n { Err(io::ErrorKind::UnexpectedEof.into()) } else { Ok(()) }
}

fn inflate(z: &[u8], max: usize) -> Result<Vec<u8>> {
    // Manche Hosts lassen den Kopf von zlib weg
    let zlib = z.len() > 2 && z[0] & 15 == 8 && u16::from_be_bytes([z[0], z[1]]) % 31 == 0;
    let mut out = Vec::with_capacity(max + 1);
    Decompress::new(zlib).decompress_vec(z, &mut out, FlushDecompress::Finish)?;
    ensure!(out.len() <= max, "größer als erlaubt");
    Ok(out)
}

impl Stream {
    fn new(r: Counted) -> Result<Self> {
        let mut r = BufReader::with_capacity(1 << 20, r);
        let mut h = [0; SECTOR as usize];
        r.read_exact(&mut h).context("VMDK-Kopf")?;
        ensure!(h.starts_with(b"KDMV"), "kein VMDK im Export (Kennung fehlt)");
        let flags = u32_at(&h, 8);
        ensure!((flags >> 16) & 3 == 3 && h[77..79] == [1, 0], "VMDK ist nicht stream-optimiert (Flags {flags:#x})");
        let (size, grain, head) = (u64_at(&h, 12), u64_at(&h, 20), u64_at(&h, 64));
        ensure!((1..=32768).contains(&grain) && head >= 1 && size < 1 << 50, "VMDK-Kopf ungültig (Grain {grain}, Kopf {head})");
        skip(&mut r, (head - 1).saturating_mul(SECTOR)).context("VMDK-Kopf")?;
        Ok(Self { r, grain: grain * SECTOR, size: size * SECTOR, next: 0 })
    }

    /// Das nächste Stück, das nach `done` endet. `None` am Ende.
    fn read(&mut self, done: u64) -> Result<Option<Grain>> {
        loop {
            let mut m = [0; 16];
            self.r.read_exact(&mut m[..12])?;
            let (val, len) = (u64_at(&m, 0), u32_at(&m, 8));
            if len == 0 {
                self.r.read_exact(&mut m[12..])?;
                skip(&mut self.r, SECTOR - 16)?;
                if u32_at(&m, 12) == 0 {
                    return Ok(None);
                }
                skip(&mut self.r, val.saturating_mul(SECTOR))?;
                continue;
            }
            let start = val.saturating_mul(SECTOR);
            ensure!(start >= self.next && start < self.size, "Block bei {start} außerhalb der Reihenfolge");
            ensure!(len <= 2 * self.grain + 4096, "Block bei {start} ist zu groß");
            self.next = start + self.grain;
            let pad = (12 + len).next_multiple_of(SECTOR) - 12 - len;
            if self.next <= done {
                skip(&mut self.r, len + pad)?;
                continue;
            }
            let mut z = vec![0; len as usize];
            self.r.read_exact(&mut z)?;
            skip(&mut self.r, pad)?;
            let data = inflate(&z, self.grain.min(self.size - start) as usize).with_context(|| format!("Block bei {start}"))?;
            return Ok(Some(Grain { start, data }));
        }
    }
}

/// Platte aus einem Export. Reißt die Verbindung ab, holt er sie noch einmal
/// und übergeht, was schon gelesen ist.
pub struct Export<F> {
    pub open: F,
    pub size: u64,
    /// Vom Host empfangene Byte, für dessen Fortschrittsanzeige.
    pub received: Arc<AtomicU64>,
    pub pause: Duration,
    s: Option<Stream>,
    cur: Option<Grain>,
    done: u64,
    end: bool,
}

impl<F: FnMut() -> Result<Body>> Export<F> {
    pub fn new(open: F, size: u64, received: Arc<AtomicU64>) -> Self {
        Self { open, size, received, pause: Duration::from_secs(3), s: None, cur: None, done: 0, end: false }
    }

    fn advance(&mut self) -> Result<()> {
        let mut n = 0;
        loop {
            let r = (|| {
                if self.s.is_none() {
                    self.s = Some(Stream::new(Counted { r: (self.open)()?, n: self.received.clone() })?);
                }
                self.s.as_mut().map_or(Ok(None), |s| s.read(self.done))
            })();
            match r {
                Ok(g) => {
                    self.end = g.is_none();
                    self.cur = g;
                    return Ok(());
                }
                Err(e) if n == 3 => return Err(e.context("Export der Platte abgebrochen")),
                Err(_) => {
                    n += 1;
                    self.s = None;
                    sleep(self.pause * n);
                }
            }
        }
    }
}

impl<F: FnMut() -> Result<Body>> DiskReader for Export<F> {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, b: &mut [u8], at: u64) -> Result<()> {
        ensure!(at >= self.done, "Rücksprung auf {at} nicht möglich");
        let end = at + b.len() as u64;
        b.fill(0);
        while !self.end {
            let Some(g) = &self.cur else {
                self.advance()?;
                continue;
            };
            let (from, to) = (g.start, g.start + g.data.len() as u64);
            if from >= end {
                break;
            }
            let (lo, hi) = (from.max(at), to.min(end));
            if lo < hi {
                b[(lo - at) as usize..(hi - at) as usize].copy_from_slice(&g.data[(lo - from) as usize..(hi - from) as usize]);
            }
            if to > end {
                break;
            }
            self.done = to.max(self.done);
            self.cur = None;
        }
        self.done = self.done.max(end);
        Ok(())
    }
}

/// Rohe Platte vom Datastore. Bereiche außerhalb von `areas` sind leer und
/// werden nicht abgeholt.
pub struct Direct<F> {
    /// Liefert die Datei ab einer Stelle.
    pub open: F,
    pub size: u64,
    /// Belegte Bereiche als Anfang und Ende. `None`: alles lesen.
    pub areas: Option<Vec<(u64, u64)>>,
    body: Option<(Body, u64)>,
}

/// So große Lücken liest er lieber mit, als neu anzufragen.
const GAP: u64 = 4 << 20;

impl<F: FnMut(u64) -> Result<Body>> Direct<F> {
    pub fn new(open: F, size: u64, areas: Option<Vec<(u64, u64)>>) -> Self {
        Self { open, size, areas, body: None }
    }

    /// Ist `at` belegt, und bis wohin gilt das?
    fn used(&self, at: u64) -> (bool, u64) {
        let Some(a) = &self.areas else { return (true, self.size) };
        match a.get(a.partition_point(|a| a.1 <= at)) {
            None => (false, self.size),
            Some(&(from, to)) => {
                if from <= at {
                    (true, to)
                } else {
                    (false, from)
                }
            }
        }
    }

    fn part(&mut self, b: &mut [u8], at: u64) -> Result<()> {
        if let Some((r, pos)) = &mut self.body {
            if at < *pos || at - *pos > GAP || skip(r, at - *pos).is_err() {
                self.body = None;
            }
        }
        let r = match &mut self.body {
            Some((r, pos)) => {
                *pos = at + b.len() as u64;
                r
            }
            none => &mut none.insert(((self.open)(at)?, at + b.len() as u64)).0,
        };
        Ok(r.read_exact(b)?)
    }
}

impl<F: FnMut(u64) -> Result<Body>> DiskReader for Direct<F> {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, b: &mut [u8], at: u64) -> Result<()> {
        let mut n = 0;
        while n < b.len() {
            let pos = at + n as u64;
            let (used, until) = self.used(pos);
            let len = (b.len() - n).min((until - pos) as usize);
            if len == 0 {
                bail!("Lesen hinter dem Ende der Platte");
            }
            let part = &mut b[n..n + len];
            if used {
                let mut tries = 1;
                while let Err(e) = self.part(part, pos) {
                    self.body = None;
                    ensure!(tries < 4, "Platte nicht lesbar bei {pos}: {e:#}");
                    sleep(Duration::from_secs(2 * tries));
                    tries += 1;
                }
            } else {
                part.fill(0);
            }
            n += len;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    const GRAIN: usize = 128 * 512;

    /// 5 Stücke, belegt sind 1, 2 und das kürzere letzte.
    fn export() -> (Vec<u8>, Vec<u8>) {
        let size = 4 * GRAIN + 1024;
        let mut disk = vec![0; size];
        let mut f = vec![0; 1024];
        f[..4].copy_from_slice(b"KDMV");
        f[8..12].copy_from_slice(&(3u32 << 16).to_le_bytes());
        f[12..20].copy_from_slice(&(size as u64 / 512).to_le_bytes());
        f[20..28].copy_from_slice(&128u64.to_le_bytes());
        f[64..72].copy_from_slice(&2u64.to_le_bytes());
        f[77] = 1;
        for g in [1, 2, 4] {
            let part = &mut disk[g * GRAIN..((g + 1) * GRAIN).min(size)];
            part.iter_mut().enumerate().for_each(|(i, b)| *b = (i * g % 251) as u8);
            let mut z = ZlibEncoder::new(vec![], Compression::fast());
            z.write_all(part).unwrap();
            let z = z.finish().unwrap();
            f.extend((g as u64 * 128).to_le_bytes());
            f.extend((z.len() as u32).to_le_bytes());
            f.extend(z);
            f.resize(f.len().next_multiple_of(512), 0);
            // eine Tabelle dazwischen
            f.extend(1u64.to_le_bytes());
            f.extend([0, 0, 0, 0, 1, 0, 0, 0]);
            f.resize(f.len().next_multiple_of(512) + 512, 9);
        }
        f.resize(f.len() + 512, 0);
        (f, disk)
    }

    fn all(r: &mut impl DiskReader, block: usize) -> Vec<u8> {
        let mut out = vec![1; r.size() as usize];
        let mut at = 0;
        for b in out.chunks_mut(block) {
            r.read_at(b, at).unwrap();
            at += b.len() as u64;
        }
        out
    }

    #[test]
    fn export_with_broken_connection() {
        let (f, disk) = export();
        for (block, cut) in [(100_000, f.len()), (4096, f.len()), (1 << 20, 3000), (30_000, 5000)] {
            let (f, mut first) = (f.clone(), true);
            let open = move || {
                let n = if std::mem::take(&mut first) { cut } else { f.len() };
                Ok(Box::new(io::Cursor::new(f[..n].to_vec())) as Body)
            };
            let n = Arc::default();
            let mut r = Export::new(open, disk.len() as u64, Arc::clone(&n));
            r.pause = Duration::ZERO;
            assert!(all(&mut r, block) == disk, "Block {block}, Abriss bei {cut}");
            assert!(n.load(Relaxed) > 0 && r.read_at(&mut [0; 9], 0).is_err());
        }
    }

    #[test]
    fn rejects_garbage() {
        for f in [vec![0; 2048], b"KDMV".to_vec(), export().0[..5000].to_vec()] {
            let mut r = Export::new(move || Ok(Box::new(io::Cursor::new(f.clone())) as Body), 1 << 20, Arc::default());
            r.pause = Duration::ZERO;
            assert!(r.read_at(&mut vec![0; 1 << 20], 0).is_err());
        }
    }

    #[test]
    fn reads_only_used_areas() {
        let mut disk: Vec<u8> = (0..12usize << 20).map(|i| (i % 253) as u8).collect();
        let areas = vec![(1000, 5000), (5000, 9000), (11 << 20, 12 << 20)];
        let asked = std::cell::RefCell::new(vec![]);
        let d = disk.clone();
        let open = |at: u64| {
            asked.borrow_mut().push(at);
            // Die erste Verbindung reißt nach 2000 Byte ab
            let end = if asked.borrow().len() == 1 { 3000 } else { d.len() };
            Ok(Box::new(io::Cursor::new(d[at as usize..end].to_vec())) as Body)
        };
        let mut r = Direct::new(open, disk.len() as u64, Some(areas));
        let got = all(&mut r, 1 << 20);
        disk[..1000].fill(0);
        disk[9000..11 << 20].fill(0);
        assert!(got == disk);
        assert_eq!(*asked.borrow(), [1000, 1000, 11 << 20]);
    }
}
