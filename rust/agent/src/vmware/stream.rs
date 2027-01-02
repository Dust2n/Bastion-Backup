//! Liest Platten vom Host und schreibt sie dorthin, immer der Reihe nach.
//!
//! Beides geschieht als „stream-optimized VMDK“: Kopf, dann die belegten
//! Stücke, jedes für sich verdichtet und mit seiner Stelle versehen. Was
//! fehlt, ist leer.

use crate::target::DiskWriter;
use crate::upload::lock;
use crate::vm::DiskReader;
use anyhow::{Context, Result, anyhow, bail, ensure};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use flate2::write::ZlibEncoder;
use flate2::{Compression, Decompress, FlushDecompress};
use std::io::{self, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep, spawn};
use std::time::{Duration, Instant};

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
    /// Bis hier ist der Host schon.
    seen: Arc<AtomicU64>,
}

fn skip(r: &mut impl Read, n: u64) -> io::Result<()> {
    if io::copy(&mut r.take(n), &mut io::sink())? < n { Err(io::ErrorKind::UnexpectedEof.into()) } else { Ok(()) }
}

fn inflate(z: &[u8], max: usize) -> Result<Vec<u8>> {
    // Manche Hosts lassen den Kopf von zlib weg
    let zlib = z.len() > 2 && z[0] & 15 == 8 && u16::from_be_bytes([z[0], z[1]]).is_multiple_of(31);
    let mut out = Vec::with_capacity(max + 1);
    Decompress::new(zlib).decompress_vec(z, &mut out, FlushDecompress::Finish)?;
    ensure!(out.len() <= max, "größer als erlaubt");
    Ok(out)
}

impl Stream {
    fn new(r: Counted, seen: Arc<AtomicU64>) -> Result<Self> {
        let mut r = BufReader::with_capacity(1 << 20, r);
        let mut h = [0; SECTOR as usize];
        r.read_exact(&mut h).context("VMDK-Kopf")?;
        ensure!(h.starts_with(b"KDMV"), "kein VMDK im Export (Kennung fehlt)");
        let flags = u32_at(&h, 8);
        ensure!((flags >> 16) & 3 == 3 && h[77..79] == [1, 0], "VMDK ist nicht stream-optimiert (Flags {flags:#x})");
        let (size, grain, head) = (u64_at(&h, 12), u64_at(&h, 20), u64_at(&h, 64));
        ensure!((1..=32768).contains(&grain) && head >= 1 && size < 1 << 50, "VMDK-Kopf ungültig (Grain {grain}, Kopf {head})");
        skip(&mut r, (head - 1).saturating_mul(SECTOR)).context("VMDK-Kopf")?;
        Ok(Self { r, grain: grain * SECTOR, size: size * SECTOR, next: 0, seen })
    }

    /// Das nächste Stück, das nach `done` endet. `None` am Ende.
    fn read(&mut self, done: u64) -> Result<Option<Grain>> {
        loop {
            let mut m = [0; 16];
            self.r.read_exact(&mut m[..12])?;
            let (val, len) = (u64_at(&m, 0), u32_at(&m, 8));
            if len == 0 {
                self.r.read_exact(&mut m[12..])?;
                let mut rest = [0; SECTOR as usize - 16];
                self.r.read_exact(&mut rest)?;
                match u32_at(&m, 12) {
                    0 => return Ok(None),
                    // In leeren Bereichen alle 10 Sekunden: wo der Host gerade liest
                    4 => self.seen.store(u64_at(&rest, 0).saturating_mul(SECTOR), Relaxed),
                    _ => {}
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
    seen: Arc<AtomicU64>,
}

impl<F: FnMut() -> Result<Body>> Export<F> {
    pub fn new(open: F, size: u64, received: Arc<AtomicU64>) -> Self {
        Self { open, size, received, pause: Duration::from_secs(3), s: None, cur: None, done: 0, end: false, seen: Arc::default() }
    }

    fn advance(&mut self) -> Result<()> {
        let mut n = 0;
        loop {
            let r = (|| {
                if self.s.is_none() {
                    self.s = Some(Stream::new(Counted { r: (self.open)()?, n: self.received.clone() }, self.seen.clone())?);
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

    fn position(&self) -> Option<Arc<AtomicU64>> {
        Some(self.seen.clone())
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
        if let Some((r, pos)) = &mut self.body
            && (at < *pos || at - *pos > GAP || skip(r, at - *pos).is_err())
        {
            self.body = None;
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

/// So viele Stücke stehen in einer Tabelle.
const TABLE: u64 = 512;
/// Größe eines Stücks beim Schreiben.
const GRAIN: u64 = 128 * SECTOR;

/// So lange darf der Host nichts hören. Der Dienst des vCenters auf dem Host
/// gibt nach 50 Sekunden auf.
const QUIET: Duration = Duration::from_secs(10);

/// Gibt weiter, was hier geschrieben wird, an eine Übertragung in einem
/// eigenen Thread.
pub struct Pipe {
    out: Option<Sender<Vec<u8>>>,
    sent: Option<JoinHandle<Result<()>>>,
}

impl Pipe {
    pub fn new(send: impl FnOnce(Box<dyn Read + Send>) -> Result<()> + Send + 'static) -> Self {
        let (out, r) = bounded(64);
        let sent = spawn(move || send(Box::new(Parts { r, cur: io::Cursor::default(), end: false })));
        Self { out: Some(out), sent: Some(sent) }
    }

    pub fn send(&mut self, b: Vec<u8>) -> Result<()> {
        if self.out.as_ref().is_some_and(|o| o.send(b).is_ok()) {
            return Ok(());
        }
        self.out = None;
        // Niemand liest mehr, der Grund steht im Ergebnis
        match self.sent.take().map(JoinHandle::join) {
            Some(Ok(Err(e))) => Err(e.context("Der Host nimmt keine Daten mehr an")),
            _ => bail!("Übertragung abgebrochen"),
        }
    }

    /// Wartet, bis alles angekommen ist.
    pub fn finish(&mut self) -> Result<()> {
        self.send(vec![])?;
        self.out = None;
        let sent = self.sent.take().context("Übertragung schon beendet")?;
        sent.join().map_err(|_| anyhow!("interner Fehler"))?.context("Übertragung")
    }
}

/// Das andere Ende: was der Host liest. Fehlt das leere Stück am Schluss, ist
/// die Datei unvollständig, und der Host erfährt es als Fehler.
struct Parts {
    r: Receiver<Vec<u8>>,
    cur: io::Cursor<Vec<u8>>,
    end: bool,
}

impl Read for Parts {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.cur.read(b)?;
            if n > 0 || self.end {
                return Ok(n);
            }
            let next = self.r.recv().map_err(|_| io::Error::other("abgebrochen"))?;
            self.end = next.is_empty();
            self.cur = io::Cursor::new(next);
        }
    }
}

/// Schreibt eine Platte, der Reihe nach und ohne leere Stücke. In einem großen
/// leeren Bereich oder einer Pause hält ein eigener Thread die Verbindung.
pub struct Import {
    w: Arc<Mutex<Writer>>,
    _alive: Sender<()>,
}

struct Writer {
    pipe: Pipe,
    moved: Arc<AtomicU64>,
    size: u64,
    /// Nummer und Inhalt des angefangenen Stücks
    grain: (u64, Vec<u8>),
    /// Geschriebene Byte
    pos: u64,
    table: Vec<u32>,
    tables: Vec<u32>,
    /// Da ging zuletzt etwas an den Host.
    sent: Instant,
    /// Warum die Verbindung in einer Pause abriss
    lost: Option<anyhow::Error>,
}

fn head(size: u64, tables: u64) -> Vec<u8> {
    let mut h = vec![0; SECTOR as usize];
    h[..4].copy_from_slice(b"KDMV");
    h[4..8].copy_from_slice(&3u32.to_le_bytes());
    h[8..12].copy_from_slice(&0x30001u32.to_le_bytes()); // verdichtet, mit Marken
    for (at, v) in [(12, size / SECTOR), (20, GRAIN / SECTOR), (28, 1), (36, 1), (56, tables), (64, 128)] {
        h[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    h[44..48].copy_from_slice(&(TABLE as u32).to_le_bytes());
    h[73..79].copy_from_slice(b"\n \r\n\x01\0");
    h
}

fn mark(val: u64, kind: u32) -> Vec<u8> {
    let mut m = [val.to_le_bytes().as_slice(), &[0; 4], &kind.to_le_bytes()].concat();
    m.resize(SECTOR as usize, 0);
    m
}

fn numbers(all: &[u32]) -> Vec<u8> {
    let mut b: Vec<u8> = all.iter().flat_map(|n| n.to_le_bytes()).collect();
    b.resize(b.len().next_multiple_of(SECTOR as usize), 0);
    b
}

impl Import {
    /// `send` überträgt, was es lesen kann, und läuft in einem eigenen Thread.
    pub fn new(size: u64, moved: Arc<AtomicU64>, send: impl FnOnce(Box<dyn Read + Send>) -> Result<()> + Send + 'static) -> Result<Self> {
        Self::with(size, moved, QUIET, send)
    }

    fn with(
        size: u64,
        moved: Arc<AtomicU64>,
        quiet: Duration,
        send: impl FnOnce(Box<dyn Read + Send>) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let w = Arc::new(Mutex::new(Writer::new(size, moved, send)?));
        let (alive, stopped) = bounded(0);
        let w1 = w.clone();
        spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(quiet / 2) {
                let mut w = lock(&w1);
                if w.sent.elapsed() >= quiet
                    && let Err(e) = w.beat()
                {
                    w.lost = Some(e);
                    return;
                }
            }
        });
        Ok(Self { w, _alive: alive })
    }
}

impl Writer {
    fn new(size: u64, moved: Arc<AtomicU64>, send: impl FnOnce(Box<dyn Read + Send>) -> Result<()> + Send + 'static) -> Result<Self> {
        let size = size.next_multiple_of(1024);
        let count = size.div_ceil(GRAIN * TABLE) as usize;
        let pipe = Pipe::new(send);
        let mut i =
            Self { pipe, moved, size, grain: (0, vec![]), pos: 0, table: vec![], tables: vec![0; count], sent: Instant::now(), lost: None };
        let mut h = head(size, u64::MAX);
        let text = format!(
            "# Disk DescriptorFile\nversion=1\nCID=fffffffe\nparentCID=ffffffff\ncreateType=\"streamOptimized\"\n\
             RDONLY {} SPARSE \"disk.vmdk\"\nddb.adapterType = \"lsilogic\"\nddb.virtualHWVersion = \"13\"\n",
            size / SECTOR
        );
        h.extend(text.as_bytes());
        h.resize((128 * SECTOR) as usize, 0);
        i.send(h)?;
        Ok(i)
    }

    fn send(&mut self, b: Vec<u8>) -> Result<()> {
        if let Some(e) = self.lost.take() {
            return Err(e);
        }
        self.pos += b.len() as u64;
        self.moved.fetch_add(b.len() as u64, Relaxed);
        self.pipe.send(b)?;
        self.sent = Instant::now();
        Ok(())
    }

    /// Schickt den Stand der Tabelle. Im Verzeichnis steht später nur die
    /// fertige, diese hier überliest der Host.
    fn beat(&mut self) -> Result<()> {
        let mut t = self.table.clone();
        t.resize(TABLE as usize, 0);
        self.table_of(&t)
    }

    fn table_of(&mut self, t: &[u32]) -> Result<()> {
        let t = numbers(t);
        self.send([mark(t.len() as u64 / SECTOR, 1), t].concat())
    }

    /// Schickt das angefangene Stück und, wo sie voll ist, die Tabelle.
    fn flush(&mut self, next: u64) -> Result<()> {
        let (n, mut data) = std::mem::replace(&mut self.grain, (next, vec![]));
        if data.iter().any(|b| *b != 0) {
            // Das letzte Stück endet mit der Platte
            data.resize(GRAIN.min(self.size - n * GRAIN) as usize, 0);
            let mut z = ZlibEncoder::new([0; 12].to_vec(), Compression::fast());
            z.write_all(&data)?;
            let mut z = z.finish()?;
            let len = z.len() as u32 - 12;
            z[..8].copy_from_slice(&(n * GRAIN / SECTOR).to_le_bytes());
            z[8..12].copy_from_slice(&len.to_le_bytes());
            z.resize(z.len().next_multiple_of(SECTOR as usize), 0);
            self.table.resize(TABLE as usize, 0);
            self.table[(n % TABLE) as usize] = self.sector()?;
            self.send(z)?;
        }
        if next / TABLE != n / TABLE && !self.table.is_empty() {
            let t = std::mem::take(&mut self.table);
            // Sie folgt auf ihre Marke
            self.tables[(n / TABLE) as usize] = self.sector()? + 1;
            self.table_of(&t)?;
        }
        Ok(())
    }

    fn sector(&self) -> Result<u32> {
        u32::try_from(self.pos / SECTOR).context("Platte ist verdichtet größer als 2 TiB")
    }

    fn finish(&mut self) -> Result<()> {
        self.flush(self.tables.len() as u64 * TABLE)?;
        let t = numbers(&self.tables);
        self.send(mark(t.len() as u64 / SECTOR, 2))?;
        let at = self.sector()?;
        self.send(t)?;
        self.send([mark(1, 3), head(self.size, at.into()), mark(0, 0)].concat())?;
        self.pipe.finish()
    }

    fn write(&mut self, mut b: &[u8], mut at: u64) -> Result<()> {
        ensure!(at + b.len() as u64 <= self.size, "Schreiben hinter dem Ende der Platte");
        while !b.is_empty() {
            let (n, from) = (at / GRAIN, (at % GRAIN) as usize);
            ensure!(n > self.grain.0 || n == self.grain.0 && from >= self.grain.1.len(), "Rücksprung auf {at} nicht möglich");
            if n != self.grain.0 {
                self.flush(n)?;
            }
            let len = b.len().min(GRAIN as usize - from);
            self.grain.1.resize(from, 0);
            self.grain.1.extend(&b[..len]);
            (b, at) = (&b[len..], at + len as u64);
        }
        Ok(())
    }
}

impl DiskWriter for Import {
    fn write_at(&mut self, b: &[u8], at: u64) -> Result<()> {
        lock(&self.w).write(b, at)
    }

    fn zeroed(&self) -> bool {
        true
    }

    fn close(self: Box<Self>) -> Result<()> {
        lock(&self.w).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GRAIN: usize = super::GRAIN as usize;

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
            // und wo der Host gerade liest
            f.extend([0; 12]);
            f.extend([4, 0, 0, 0]);
            f.extend((g as u64 * 128 + 7).to_le_bytes());
            f.resize(f.len().next_multiple_of(512), 0);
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
            assert_eq!(r.position().unwrap().load(Relaxed), (4 * 128 + 7) * 512);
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

    /// Was `Import` schreibt, liest `Export` genauso zurück.
    #[test]
    fn writes_what_it_reads() {
        // Mehr als eine Tabelle, dazwischen leer, am Ende ein halbes Stück
        let size = 70 * (1 << 20) + 1024;
        let mut disk = vec![0; size];
        for (from, to) in [(0, 5000), (3 * GRAIN - 7, 3 * GRAIN + 9), (69 << 20, size)] {
            disk[from..to].iter_mut().enumerate().for_each(|(i, b)| *b = (i % 250 + 1) as u8);
        }
        let (tx, rx) = bounded(1);
        let keep = move |mut r: Box<dyn Read + Send>| {
            let mut all = vec![];
            r.read_to_end(&mut all)?;
            Ok(tx.send(all)?)
        };
        let mut w = Import::new(size as u64, Arc::default(), keep).unwrap();
        for (i, b) in disk.chunks(1 << 20).enumerate().filter(|(_, b)| b.iter().any(|x| *x != 0)) {
            w.write_at(b, (i as u64) << 20).unwrap();
        }
        assert!(w.write_at(&[1], 0).is_err());
        Box::new(w).close().unwrap();
        let f = rx.recv().unwrap();
        // Vom Fuß über das Verzeichnis und die Tabelle zum ersten Stück
        let foot = &f[f.len() - 1024..];
        let at = |sector: u64, i: usize| u32_at(&f, sector as usize * 512 + 4 * i);
        let first = at(at(u64_at(foot, 56), 0), 0);
        assert_eq!((foot.starts_with(b"KDMV"), u64_at(&f, first as usize * 512)), (true, 0));
        assert_eq!(at(u64_at(foot, 56), 1), 0, "leere Tabelle");
        let mut r = Export::new(move || Ok(Box::new(io::Cursor::new(f.clone())) as Body), size as u64, Arc::default());
        assert!(all(&mut r, 1 << 20) == disk);

        let broken = |mut r: Box<dyn Read + Send>| Ok(io::copy(&mut r, &mut io::sink()).map(drop)?);
        let w = Import::new(1 << 20, Arc::default(), broken).unwrap();
        drop(lock(&w.w).pipe.out.take());
        assert!(lock(&w.w).finish().is_err());

        // Reißt die Verbindung in einer Pause ab, geht die Ursache nicht verloren
        let broken = |_r: Box<dyn Read + Send>| {
            sleep(Duration::from_millis(50));
            bail!("Host ist weg")
        };
        let w = Import::with(1 << 20, Arc::default(), Duration::from_millis(10), broken).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while lock(&w.w).lost.is_none() {
            assert!(Instant::now() < end);
            sleep(Duration::from_millis(5));
        }
        let e = Box::new(w).close().unwrap_err();
        assert!(format!("{e:#}").ends_with("Host ist weg"), "{e:#}");
    }

    /// Kommt länger nichts, hört der Host trotzdem etwas, und die Platte
    /// bleibt dieselbe.
    #[test]
    fn never_silent() {
        let size = 3 * TABLE as usize * GRAIN;
        let mut disk = vec![0; size];
        let used = [(5 * GRAIN, 7 * GRAIN), (9 * GRAIN, 9 * GRAIN + 300), (size - GRAIN, size)];
        for (from, to) in used {
            disk[from..to].iter_mut().enumerate().for_each(|(i, b)| *b = (i % 250 + 1) as u8);
        }
        let (tx, rx) = bounded(1);
        let keep = move |mut r: Box<dyn Read + Send>| {
            let mut all = vec![];
            r.read_to_end(&mut all)?;
            Ok(tx.send(all)?)
        };
        let moved = Arc::new(AtomicU64::new(0));
        let mut w = Import::with(size as u64, Arc::clone(&moved), Duration::from_millis(20), keep).unwrap();
        for (from, to) in used {
            let before = moved.load(Relaxed);
            let end = Instant::now() + Duration::from_secs(5);
            while moved.load(Relaxed) < before + 3 * 2560 {
                assert!(Instant::now() < end, "stumm vor {from}");
                sleep(Duration::from_millis(5));
            }
            w.write_at(&disk[from..to], from as u64).unwrap();
        }
        Box::new(w).close().unwrap();
        let f = rx.recv().unwrap();
        // Das Verzeichnis kennt nur die fertigen Tabellen mit allen Stücken
        let at = |sector: u64, i: usize| u32_at(&f, sector as usize * 512 + 4 * i);
        let list = u64_at(&f[f.len() - 1024..], 56);
        let full = |t: usize| (0..TABLE as usize).filter(|i| at(at(list, t), *i) > 0).collect::<Vec<_>>();
        assert_eq!((full(0), at(list, 1), full(2)), (vec![5, 6, 9], 0, vec![TABLE as usize - 1]));
        let mut r = Export::new(move || Ok(Box::new(io::Cursor::new(f.clone())) as Body), size as u64, Arc::default());
        assert!(all(&mut r, 1 << 20) == disk);
    }
}
