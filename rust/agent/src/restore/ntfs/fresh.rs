//! Füllt ein frisch formatiertes NTFS, ohne es einzuhängen.
//!
//! Alles ist vorher leer und kommt in einem Durchgang. Deshalb liegen die
//! Inhalte lückenlos hintereinander und gehen in großen Stücken auf die Platte.
//! Dateieinträge, Ordner und Rechte entstehen erst am Schluss, jeweils am Stück.
//! `ntfs-3g` ändert dafür bei jeder Datei mehrere Stellen der Platte.

use super::{DATA as MAIN, Extras, Fill, NAMED, Parser, Parts, SETTABLE, SPARSE_BLOCK, extra, needs_short, stream_name, times};
use crate::restore::{Sink, plain};
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::model::{Kind, Node};
use crossbeam_channel::{Receiver, Sender, bounded};
use rustix::fs::OFlags;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// Nur diese Größen, so legt `mkfs.ntfs` jedes Volume bis 16 TB an.
const CLUSTER: u64 = 4096;
const RECORD: usize = 1024;
/// Vier Dateieinträge je Cluster.
const PER_CLUSTER: u64 = CLUSTER / RECORD as u64;
/// So groß sind die Stücke auf dem Weg zur Platte, und so viele sind unterwegs.
const PIECE: usize = 4 << 20;
const FLYING: usize = 6;
/// Lücken beginnen und enden nur an solchen Grenzen, so verlangt es Windows.
const UNIT: u64 = 16;
/// Kleinerer Inhalt steht im Dateieintrag.
const INLINE: usize = 600;

const INFO: u32 = 0x10;
const LIST: u32 = 0x20;
const NAME: u32 = 0x30;
const OBJECT: u32 = 0x40;
const SECURITY: u32 = 0x50;
const DATA: u32 = 0x80;
const ROOT: u32 = 0x90;
const BLOCKS: u32 = 0xa0;
const BITMAP: u32 = 0xb0;
const REPARSE: u32 = 0xc0;
const EA_INFO: u32 = 0xd0;
const EA: u32 = 0xe0;

const SPARSE: u32 = 0x200;
const LINKED: u32 = 0x400;
const DIRECTORY: u32 = 0x1000_0000;

const ROOT_DIR: u64 = 5;
const SECURE: u64 = 9;
const UPCASE: u64 = 10;
const EXTEND: u64 = 11;

fn u16_at(b: &[u8], at: usize) -> Result<u16> {
    let b = b.get(at..at + 2).context("NTFS beschädigt")?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from(u16_at(b, at)?) | u32::from(u16_at(b, at + 2)?) << 16)
}

fn u64_at(b: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from(u32_at(b, at)?) | u64::from(u32_at(b, at + 4)?) << 32)
}

fn put(b: &mut [u8], at: usize, v: &[u8]) {
    b[at..at + v.len()].copy_from_slice(v);
}

fn pad(b: &mut Vec<u8>, to: usize) {
    b.resize(b.len().next_multiple_of(to), 0);
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn bytes(s: &[u16]) -> Vec<u8> {
    s.iter().flat_map(|c| c.to_le_bytes()).collect()
}

/// Schützt einen Block: In den letzten zwei Bytes jedes Sektors steht eine
/// Nummer, die echten Bytes stehen vorn.
fn protect(b: &mut [u8], at: usize) {
    put(b, at, &1u16.to_le_bytes());
    for i in 1..=b.len() / 512 {
        let end = i * 512 - 2;
        b.copy_within(end..end + 2, at + 2 * i);
        put(b, end, &1u16.to_le_bytes());
    }
}

fn unprotect(b: &mut [u8]) -> Result<()> {
    let at = usize::from(u16_at(b, 4)?);
    for i in 1..usize::from(u16_at(b, 6)?) {
        let end = i * 512 - 2;
        ensure!(u16_at(b, end)? == u16_at(b, at)?, "NTFS beschädigt");
        b.copy_within(at + 2 * i..at + 2 * i + 2, end);
    }
    Ok(())
}

/// Zusammenhängende Cluster. Ohne `at` eine Lücke.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Run {
    at: Option<u64>,
    len: u64,
}

fn push(runs: &mut Vec<Run>, r: Run) {
    match runs.last_mut() {
        Some(l) if l.at.map(|a| a + l.len) == r.at || (l.at, r.at) == (None, None) => l.len += r.len,
        _ => runs.push(r),
    }
}

fn clusters(runs: &[Run]) -> u64 {
    runs.iter().map(|r| r.len).sum()
}

/// Wie eine Zahl mit Vorzeichen in möglichst wenig Bytes steht.
fn short(v: i64) -> Vec<u8> {
    let n = (1..8).find(|n| v >= -(1 << (8 * n - 1)) && v < 1 << (8 * n - 1)).unwrap_or(8);
    v.to_le_bytes()[..n].to_vec()
}

/// Liste der Stücke, geteilt in Teile von höchstens `max` Bytes. Zu jedem Teil
/// gehört, wie viele Cluster er beschreibt.
fn pairs(runs: &[Run], max: usize) -> Vec<(u64, Vec<u8>)> {
    let (mut out, mut last) = (vec![(0u64, vec![])], 0);
    for r in runs {
        let len = short(r.len as i64);
        let mut to = r.at.map_or(vec![], |a| short(a as i64 - last));
        let part = out.last_mut().expect("nie leer");
        if part.1.len() + 2 + len.len() + to.len() > max && part.0.is_multiple_of(UNIT) {
            part.1.push(0);
            // Jeder Teil zählt wieder von vorn
            last = 0;
            to = r.at.map_or(vec![], |a| short(a as i64));
            out.push((0, vec![]));
        }
        let part = out.last_mut().expect("nie leer");
        part.0 += r.len;
        part.1.push((to.len() << 4 | len.len()) as u8);
        part.1.extend(len);
        part.1.extend(to);
        last = r.at.map_or(last, |a| a as i64);
    }
    out.last_mut().expect("nie leer").1.push(0);
    out
}

/// So groß sind große Speicherseiten.
const PAGE: usize = 2 << 20;

/// Speicher für die Platte. Daran ausgerichtet liegt er am Stück, und der
/// Kernel muss den Auftrag nicht zerteilen.
struct Piece {
    b: Vec<u8>,
    from: usize,
    len: usize,
    at: u64,
}

impl Piece {
    fn new() -> Self {
        let b = vec![0; PIECE + PAGE];
        let from = b.as_ptr().align_offset(PAGE);
        Self { b, from, len: 0, at: 0 }
    }

    fn data(&self) -> &[u8] {
        &self.b[self.from..self.from + self.len]
    }
}

/// Schreibt im Hintergrund.
struct Disk {
    full: Option<Sender<Piece>>,
    empty: Receiver<Piece>,
    writers: Vec<JoinHandle<()>>,
    bad: Arc<Mutex<Option<std::io::Error>>>,
}

impl Disk {
    fn new(file: File) -> Self {
        let (full, todo) = bounded::<Piece>(FLYING);
        let (back, empty) = bounded(FLYING + 2);
        (0..FLYING + 2).for_each(|_| _ = back.send(Piece::new()));
        let (file, bad) = (Arc::new(file), Arc::new(Mutex::new(None)));
        let writer = |_| {
            let (file, todo, back, bad) = (file.clone(), todo.clone(), back.clone(), bad.clone());
            thread::spawn(move || {
                for mut p in todo {
                    if let Err(e) = file.write_all_at(p.data(), p.at) {
                        crate::upload::lock(&bad).get_or_insert(e);
                    }
                    p.len = 0;
                    let _ = back.send(p);
                }
            })
        };
        let writers = (0..FLYING).map(writer).collect();
        Self { full: Some(full), empty, writers, bad }
    }

    fn check(&self) -> Result<()> {
        crate::upload::lock(&self.bad).take().map_or(Ok(()), |e| Err(anyhow!(e).context("Schreiben auf die Platte")))
    }

    /// Wartet, bis alles auf der Platte ist.
    fn finish(&mut self) -> Result<()> {
        self.full = None;
        self.writers.drain(..).for_each(|w| drop(w.join()));
        self.check()
    }
}

/// Sammelt, was hintereinander auf die Platte kommt.
#[derive(Default)]
struct Lane(Option<Piece>);

impl Lane {
    /// `b` besteht aus ganzen Clustern.
    fn write(&mut self, d: &Disk, mut at: u64, mut b: &[u8]) -> Result<()> {
        while !b.is_empty() {
            if self.0.as_ref().is_some_and(|p| p.at + p.len as u64 != at) {
                self.flush(d)?;
            }
            if self.0.is_none() {
                d.check()?;
                let mut p = d.empty.recv().context("Schreiben beendet")?;
                p.at = at;
                self.0 = Some(p);
            }
            let Some(p) = &mut self.0 else { continue };
            // Endet immer an derselben Grenze, dann passen die Stücke zu den
            // Blöcken eines RAID oder einer virtuellen Platte
            let room = PIECE - (p.at % PIECE as u64) as usize - p.len;
            let n = room.min(b.len());
            let from = p.from + p.len;
            put(&mut p.b, from, &b[..n]);
            p.len += n;
            (at, b) = (at + n as u64, &b[n..]);
            if n == room {
                self.flush(d)?;
            }
        }
        Ok(())
    }

    fn flush(&mut self, d: &Disk) -> Result<()> {
        if let Some(p) = self.0.take() {
            d.full.as_ref().and_then(|f| f.send(p).ok()).context("Schreiben beendet")?;
        }
        Ok(())
    }
}

/// Freie Bereiche als Anfang und Ende, in der Reihenfolge, in der sie sich füllen.
struct Free {
    areas: Vec<(u64, u64)>,
    /// Was davon vergeben ist.
    used: Vec<(u64, u64)>,
}

impl Free {
    fn take(&mut self, mut n: u64) -> Result<Vec<Run>> {
        let mut out = vec![];
        while n > 0 {
            let (from, to) = self.areas.first_mut().context("Die Platte ist voll")?;
            let len = n.min(*to - *from);
            push(&mut out, Run { at: Some(*from), len });
            match self.used.last_mut() {
                Some(u) if u.1 == *from => u.1 += len,
                _ => self.used.push((*from, *from + len)),
            }
            *from += len;
            n -= len;
            if from == to {
                self.areas.remove(0);
            }
        }
        Ok(out)
    }
}

/// Platte und Platz darauf.
struct Store {
    disk: Disk,
    free: Free,
    lane: Lane,
}

impl Store {
    /// Schreibt ganze Cluster an die nächste freie Stelle.
    fn add(&mut self, runs: &mut Vec<Run>, mut b: &[u8]) -> Result<()> {
        for r in self.free.take(b.len() as u64 / CLUSTER)? {
            let (now, rest) = b.split_at((r.len * CLUSTER) as usize);
            self.lane.write(&self.disk, r.at.unwrap_or(0) * CLUSTER, now)?;
            push(runs, r);
            b = rest;
        }
        Ok(())
    }

    /// Legt einen fertigen Inhalt außerhalb des Dateieintrags ab.
    fn outside(&mut self, b: &[u8]) -> Result<Body> {
        let (mut runs, size) = (vec![], b.len() as u64);
        let mut b = b.to_vec();
        pad(&mut b, CLUSTER as usize);
        self.add(&mut runs, &b)?;
        Ok(Body::Runs { runs, size })
    }
}

#[derive(Clone, Debug)]
enum Body {
    Here(Vec<u8>),
    Runs { runs: Vec<Run>, size: u64 },
}

impl Body {
    fn size(&self) -> u64 {
        match self {
            Self::Here(b) => b.len() as u64,
            Self::Runs { size, .. } => *size,
        }
    }

    /// Wie viel Platz auf der Platte belegt ist.
    fn used(&self) -> u64 {
        match self {
            Self::Here(b) => b.len().next_multiple_of(8) as u64,
            Self::Runs { runs, .. } => runs.iter().filter(|r| r.at.is_some()).map(|r| r.len * CLUSTER).sum(),
        }
    }

    fn holes(&self) -> bool {
        matches!(self, Self::Runs { runs, .. } if runs.iter().any(|r| r.at.is_none()))
    }
}

/// Inhalt, der gerade ankommt.
#[derive(Default)]
struct Incoming {
    /// Noch kein ganzer Cluster oder noch klein genug für den Dateieintrag.
    rest: Vec<u8>,
    runs: Vec<Run>,
    out: bool,
}

impl Incoming {
    fn len(&self) -> u64 {
        clusters(&self.runs) * CLUSTER + self.rest.len() as u64
    }

    fn write(&mut self, s: &mut Store, mut b: &[u8]) -> Result<()> {
        if !self.out && self.rest.len() + b.len() <= INLINE {
            self.rest.extend(b);
            return Ok(());
        }
        self.out = true;
        if !self.rest.is_empty() {
            let n = b.len().min(CLUSTER as usize - self.rest.len());
            self.rest.extend(&b[..n]);
            b = &b[n..];
            if self.rest.len() < CLUSTER as usize {
                return Ok(());
            }
            s.add(&mut self.runs, &self.rest)?;
            self.rest.clear();
        }
        let (whole, rest) = b.split_at(b.len() - b.len() % CLUSTER as usize);
        s.add(&mut self.runs, whole)?;
        self.rest.extend(rest);
        Ok(())
    }

    /// Weiter bei `at`, davor bleibt möglichst eine Lücke.
    fn seek(&mut self, s: &mut Store, at: u64) -> Result<()> {
        ensure!(at >= self.len(), "Datenstrom beschädigt");
        self.out = true;
        let unit = UNIT * CLUSTER;
        let (from, to) = (self.len().next_multiple_of(unit), at / unit * unit);
        if from < to {
            self.zeros(s, from)?;
            push(&mut self.runs, Run { at: None, len: (to - from) / CLUSTER });
        }
        self.zeros(s, at)
    }

    fn zeros(&mut self, s: &mut Store, to: u64) -> Result<()> {
        let zero = [0; CLUSTER as usize];
        while self.len() < to {
            let n = (to - self.len()).min(CLUSTER);
            self.write(s, &zero[..n as usize])?;
        }
        Ok(())
    }

    /// Endet der Inhalt vor `size`, ist der Rest eine Lücke.
    fn finish(mut self, s: &mut Store, size: u64) -> Result<Body> {
        let size = size.max(self.len());
        if !self.out && size <= INLINE as u64 {
            self.rest.resize(size as usize, 0);
            return Ok(Body::Here(self.rest));
        }
        let (unit, end) = (UNIT * CLUSTER, size.next_multiple_of(UNIT * CLUSTER));
        if self.len().next_multiple_of(unit) < end {
            self.seek(s, end)?;
        } else {
            self.zeros(s, size)?;
        }
        if self.runs.iter().any(|r| r.at.is_none()) {
            self.zeros(s, end)?;
        }
        if !self.rest.is_empty() {
            pad(&mut self.rest, CLUSTER as usize);
            s.add(&mut self.runs, &self.rest)?;
        }
        Ok(Body::Runs { runs: self.runs, size })
    }
}

#[derive(Clone, Debug)]
struct Attr {
    kind: u32,
    name: Vec<u16>,
    body: Body,
}

impl Attr {
    fn here(kind: u32, name: &str, b: Vec<u8>) -> Self {
        Self { kind, name: utf16(name), body: Body::Here(b) }
    }

    /// So steht es im Dateieintrag, in einem oder mehreren Teilen. Vorn steht
    /// jeweils die Nummer des ersten Clusters.
    fn parts(&self) -> Vec<(u64, Vec<u8>)> {
        let name = bytes(&self.name);
        let head = |outside: bool, flags: u16, at: usize| {
            let mut b = vec![0; at];
            put(&mut b, 0, &self.kind.to_le_bytes());
            (b[8], b[9]) = (outside.into(), self.name.len() as u8);
            put(&mut b, 10, &(at as u16).to_le_bytes());
            put(&mut b, 12, &flags.to_le_bytes());
            b.extend(&name);
            pad(&mut b, 8);
            b
        };
        let done = |mut b: Vec<u8>| {
            pad(&mut b, 8);
            let len = b.len() as u32;
            put(&mut b, 4, &len.to_le_bytes());
            b
        };
        match &self.body {
            Body::Here(v) => {
                let mut b = head(false, 0, 24);
                let at = b.len() as u16;
                put(&mut b, 16, &(v.len() as u32).to_le_bytes());
                put(&mut b, 20, &at.to_le_bytes());
                b[22] = u8::from(self.kind == NAME);
                b.extend(v);
                vec![(0, done(b))]
            }
            Body::Runs { runs, size } => {
                let holes = self.body.holes();
                let mut first = 0u64;
                let part = |(len, pairs): (u64, Vec<u8>)| {
                    let mut b = head(true, if holes { 0x8000 } else { 0 }, if holes && first == 0 { 72 } else { 64 });
                    let at = b.len() as u16;
                    put(&mut b, 16, &first.to_le_bytes());
                    put(&mut b, 24, &((first + len).wrapping_sub(1)).to_le_bytes());
                    put(&mut b, 32, &at.to_le_bytes());
                    if first == 0 {
                        put(&mut b, 40, &(clusters(runs) * CLUSTER).to_le_bytes());
                        put(&mut b, 48, &size.to_le_bytes());
                        put(&mut b, 56, &size.to_le_bytes());
                        if holes {
                            b[34] = UNIT.trailing_zeros() as u8;
                            put(&mut b, 64, &self.body.used().to_le_bytes());
                        }
                    }
                    b.extend(pairs);
                    first += len;
                    (first - len, done(b))
                };
                pairs(runs, 600).into_iter().map(part).collect()
            }
        }
    }
}

/// Ein Dateieintrag aus fertigen Teilen.
fn record(number: u64, sequence: u16, links: u16, flags: u16, base: u64, parts: &[&[u8]]) -> Vec<u8> {
    let mut b = vec![0; 56];
    for (i, p) in parts.iter().enumerate() {
        let at = b.len();
        b.extend(*p);
        put(&mut b, at + 14, &(i as u16).to_le_bytes());
    }
    b.extend([0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]);
    let used = b.len() as u32;
    b.resize(RECORD, 0);
    put(&mut b, 0, b"FILE");
    put(&mut b, 4, &[48, 0, 3, 0]);
    put(&mut b, 16, &sequence.to_le_bytes());
    put(&mut b, 18, &links.to_le_bytes());
    put(&mut b, 20, &56u16.to_le_bytes());
    put(&mut b, 22, &flags.to_le_bytes());
    put(&mut b, 24, &used.to_le_bytes());
    put(&mut b, 28, &(RECORD as u32).to_le_bytes());
    put(&mut b, 32, &base.to_le_bytes());
    put(&mut b, 40, &(parts.len() as u16).to_le_bytes());
    put(&mut b, 44, &(number as u32).to_le_bytes());
    protect(&mut b, 48);
    b
}

/// Ein vorhandener Dateieintrag von `mkfs.ntfs`.
struct Old {
    sequence: u16,
    links: u16,
    flags: u16,
    attrs: Vec<Attr>,
}

impl Old {
    fn parse(mut b: Vec<u8>) -> Result<Self> {
        ensure!(b.starts_with(b"FILE"), "NTFS beschädigt");
        unprotect(&mut b)?;
        let (mut at, mut attrs) = (usize::from(u16_at(&b, 20)?), vec![]);
        while u32_at(&b, at)? != u32::MAX {
            let len = u32_at(&b, at + 4)? as usize;
            let a = b.get(at..at + len).filter(|a| a.len() >= 24).context("NTFS beschädigt")?;
            let from = usize::from(u16_at(a, 10)?);
            let name = a.get(from..from + 2 * usize::from(a[9])).context("NTFS beschädigt")?;
            let body = if a[8] == 0 {
                let from = usize::from(u16_at(a, 20)?);
                Body::Here(a.get(from..from + u32_at(a, 16)? as usize).context("NTFS beschädigt")?.to_vec())
            } else {
                Body::Runs { runs: runs(&a[usize::from(u16_at(a, 32)?).min(a.len())..])?, size: u64_at(a, 48)? }
            };
            attrs.push(Attr { kind: u32_at(a, 0)?, name: name.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect(), body });
            at += len;
        }
        Ok(Self { sequence: u16_at(&b, 16)?, links: u16_at(&b, 18)?, flags: u16_at(&b, 22)?, attrs })
    }

    fn get(&self, kind: u32, name: &str) -> Option<&Body> {
        self.attrs.iter().find(|a| a.kind == kind && a.name == utf16(name)).map(|a| &a.body)
    }

    /// Nimmt etwas heraus und liefert, was es auf der Platte belegt hat.
    fn remove(&mut self, kinds: &[u32], name: &str) -> Vec<Run> {
        let name = utf16(name);
        let gone = self.attrs.extract_if(.., |a| kinds.contains(&a.kind) && a.name == name);
        gone.filter_map(|a| if let Body::Runs { runs, .. } = a.body { Some(runs) } else { None }).flatten().collect()
    }
}

fn runs(mut b: &[u8]) -> Result<Vec<Run>> {
    let (mut out, mut last) = (vec![], 0i64);
    while let Some((&head, rest)) = b.split_first().filter(|(h, _)| **h != 0) {
        let (n, m) = (usize::from(head & 15), usize::from(head >> 4));
        ensure!((1..=8).contains(&n) && m <= 8 && rest.len() >= n + m, "NTFS beschädigt");
        let int = |b: &[u8]| b.iter().rev().fold(0i64, |v, b| v << 8 | i64::from(*b));
        let shift = 64 - 8 * m as u32;
        let at = (m > 0).then(|| {
            last += int(&rest[n..n + m]) << shift >> shift;
            last as u64
        });
        push(&mut out, Run { at, len: int(&rest[..n]) as u64 });
        b = &rest[n + m..];
    }
    Ok(out)
}

fn read(dev: &File, body: &Body) -> Result<Vec<u8>> {
    let (runs, size) = match body {
        Body::Here(b) => return Ok(b.clone()),
        Body::Runs { runs, size } => (runs, *size),
    };
    let mut out = vec![];
    for r in runs {
        let from = out.len();
        out.resize(from + (r.len * CLUSTER) as usize, 0);
        if let Some(at) = r.at {
            dev.read_exact_at(&mut out[from..], at * CLUSTER)?;
        }
    }
    out.truncate(size as usize);
    Ok(out)
}

/// Name einer Datei in einem Ordner.
struct Name {
    parent: u32,
    name: Vec<u16>,
    space: u8,
}

/// Was von einer Datei bis zum Schluss im Arbeitsspeicher bleibt.
#[derive(Default)]
struct Item {
    dir: bool,
    times: Vec<u8>,
    attrib: u32,
    rights: u32,
    tag: u32,
    /// Länge der Zusatzattribute
    ea: u16,
    names: Vec<Name>,
    attrs: Vec<Attr>,
}

impl Item {
    /// Größe und belegter Platz, wie sie auch im Ordner stehen.
    fn sizes(&self) -> (u64, u64) {
        self.attrs.iter().find(|a| a.kind == DATA && a.name.is_empty()).map_or((0, 0), |a| (a.body.size(), a.body.used()))
    }

    fn info(&self) -> Vec<u8> {
        let mut b = self.times.clone();
        b.extend(self.attrib.to_le_bytes());
        b.resize(52, 0);
        b.extend(self.rights.to_le_bytes());
        b.resize(72, 0);
        b
    }

    fn name(&self, n: &Name, parent: u64) -> Vec<u8> {
        let (size, used) = self.sizes();
        let mut b = parent.to_le_bytes().to_vec();
        b.extend(&self.times);
        b.extend(used.to_le_bytes());
        b.extend(size.to_le_bytes());
        b.extend((self.attrib | if self.dir { DIRECTORY } else { 0 }).to_le_bytes());
        b.extend(if self.tag == 0 { self.ea.into() } else { self.tag }.to_le_bytes());
        b.extend([n.name.len() as u8, n.space]);
        b.extend(bytes(&n.name));
        b
    }
}

/// Rechte. Gleiche stehen nur einmal da.
struct Secure {
    known: HashMap<Vec<u8>, u32>,
    /// Kopf und Inhalt hintereinander, ohne die Kopien.
    stream: Vec<u8>,
    /// Kopf jedes Eintrags: Prüfzahl, Nummer, Stelle, Länge
    heads: Vec<[u8; 20]>,
    next: u32,
}

/// Danach kommt jeweils eine Kopie.
const HALF: usize = 1 << 18;

impl Secure {
    fn hash(b: &[u8]) -> u32 {
        b.as_chunks().0.iter().fold(0u32, |h, c| u32::from_le_bytes(*c).wrapping_add(h.rotate_left(3)))
    }

    fn add(&mut self, sd: &[u8]) -> u32 {
        if let Some(id) = self.known.get(sd) {
            return *id;
        }
        let id = self.next;
        self.next += 1;
        self.put(id, sd);
        id
    }

    fn put(&mut self, id: u32, sd: &[u8]) {
        let len = sd.len() + 20;
        pad(&mut self.stream, 16);
        if self.stream.len() % HALF + len > HALF {
            pad(&mut self.stream, HALF);
        }
        // Jede Hälfte steht zweimal da
        let at = self.stream.len() + self.stream.len() / HALF * HALF;
        let mut h = [0; 20];
        put(&mut h, 0, &Self::hash(sd).to_le_bytes());
        put(&mut h, 4, &id.to_le_bytes());
        put(&mut h, 8, &(at as u64).to_le_bytes());
        put(&mut h, 16, &(len as u32).to_le_bytes());
        self.stream.extend(h);
        self.stream.extend(sd);
        self.heads.push(h);
        self.known.insert(sd.to_vec(), id);
    }

    /// Mit den Kopien, wie es auf der Platte steht.
    fn whole(&self) -> Vec<u8> {
        let mut out = vec![];
        for half in self.stream.chunks(HALF) {
            out.extend(half);
            pad(&mut out, HALF);
            out.extend(half);
        }
        out
    }
}

/// Setzt Einträge zu einem Verzeichnis zusammen. Sie sind schon sortiert.
/// `per` ist die Art der Einträge, `order` die Sortierung. Höchstens `most`
/// Bytes davon stehen im Dateieintrag.
fn index(s: &mut Store, name: &str, per: u32, order: u32, most: usize, mut entries: Vec<Vec<u8>>) -> Result<Vec<Attr>> {
    const ROOM: usize = CLUSTER as usize - 24 - 40 - 16 - 8;
    let end = |child: Option<u64>| {
        let mut e = vec![0; 16];
        e[12] = 2;
        child.into_iter().for_each(|c| link(&mut e, c));
        put(&mut e, 8, &(16 + 8 * u16::from(child.is_some())).to_le_bytes());
        e
    };
    /// Hängt den Verweis auf einen Block an.
    fn link(e: &mut Vec<u8>, child: u64) {
        e.extend(child.to_le_bytes());
        let len = e.len() as u16;
        put(e, 8, &len.to_le_bytes());
        e[12] |= 1;
    }
    let head = |first: usize, used: usize, room: usize, deep: bool| {
        let mut h = vec![0; 16];
        put(&mut h, 0, &(first as u32).to_le_bytes());
        put(&mut h, 4, &(used as u32).to_le_bytes());
        put(&mut h, 8, &(room as u32).to_le_bytes());
        h[12] = deep.into();
        h
    };
    let mut blocks: Vec<u8> = vec![];
    // Der Block hinter dem letzten Eintrag der Ebene darunter
    let mut last: Option<u64> = None;
    while entries.iter().map(Vec::len).sum::<usize>() > most {
        let (mut level, mut up): (Vec<Vec<Vec<u8>>>, Vec<Vec<u8>>) = (vec![vec![]], vec![]);
        let mut used = 0;
        for e in std::mem::take(&mut entries) {
            if used + e.len() <= ROOM {
                used += e.len();
                level.last_mut().expect("nie leer").push(e);
            } else {
                // Er trennt die beiden Blöcke und steht eine Ebene höher
                up.push(e);
                level.push(vec![]);
                used = 0;
            }
        }
        // Ein leerer Block am Ende ist nicht erlaubt
        if level.last().is_some_and(Vec::is_empty)
            && let Some(sep) = up.pop()
            && let Some(x) = level.iter_mut().rev().nth(1).and_then(Vec::pop)
        {
            up.push(x);
            level.last_mut().expect("nie leer").push(sep);
        }
        let deep = last.is_some();
        let first = blocks.len() as u64 / CLUSTER;
        for (i, part) in level.iter().enumerate() {
            let number = first + i as u64;
            // Der Verweis eines getrennten Eintrags gehört an das Ende des
            // Blocks davor
            let tail = up.get(i).and_then(|e| deep.then(|| u64_at(e, e.len() - 8).unwrap_or(0))).or(last);
            let mut body = part.concat();
            body.extend(end(tail));
            let mut b = vec![0; 64];
            put(&mut b, 0, b"INDX");
            put(&mut b, 4, &[40, 0, 9, 0]);
            put(&mut b, 16, &number.to_le_bytes());
            put(&mut b, 24, &head(40, 40 + body.len(), CLUSTER as usize - 24, deep));
            b.extend(body);
            b.resize(CLUSTER as usize, 0);
            protect(&mut b, 40);
            blocks.extend(b);
        }
        for (i, e) in up.iter_mut().enumerate() {
            if deep {
                e.truncate(e.len() - 8);
            }
            link(e, first + i as u64);
        }
        last = Some(first + level.len() as u64 - 1);
        entries = up;
    }
    let mut body = entries.concat();
    body.extend(end(last));
    let mut root = [per, order, CLUSTER as u32, 1].map(u32::to_le_bytes).concat();
    root.extend(head(16, 16 + body.len(), 16 + body.len(), last.is_some()));
    root.extend(body);
    let mut out = vec![Attr::here(ROOT, name, root)];
    if !blocks.is_empty() {
        let n = blocks.len() / CLUSTER as usize;
        let mut map = vec![0xff; n / 8];
        if !n.is_multiple_of(8) {
            map.push((1 << (n % 8)) - 1);
        }
        pad(&mut map, 8);
        out.push(Attr { kind: BLOCKS, name: utf16(name), body: s.outside(&blocks)? });
        let body = if map.len() > 256 { s.outside(&map)? } else { Body::Here(map) };
        out.push(Attr { kind: BITMAP, name: utf16(name), body });
    }
    Ok(out)
}

/// Ein Eintrag für `index`. Die ersten 8 Bytes sind bei Ordnern die Datei,
/// sonst Stelle und Länge der Daten.
fn entry(first: [u8; 8], key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut e = first.to_vec();
    e.extend([0; 2]);
    e.extend((key.len() as u16).to_le_bytes());
    e.extend([0; 4]);
    e.extend(key);
    e.extend(data);
    pad(&mut e, 8);
    let len = e.len() as u16;
    put(&mut e, 8, &len.to_le_bytes());
    e
}

/// Eintrag eines Verzeichnisses, das keine Dateinamen enthält.
fn view(key: &[u8], data: &[u8], shown: usize) -> Vec<u8> {
    let mut first = [0; 8];
    put(&mut first, 0, &(16 + key.len() as u16).to_le_bytes());
    put(&mut first, 2, &(shown as u16).to_le_bytes());
    entry(first, key, data)
}

/// Die neuen Dateieinträge und wo sie liegen.
struct Table {
    runs: Vec<Run>,
    /// So viele Einträge gibt es schon.
    next: u64,
    lane: Lane,
    held: Vec<u8>,
    held_at: u64,
    /// Weitere Einträge für Dateien, die nicht in einen passen.
    extra: Vec<Vec<u8>>,
}

impl Table {
    fn at(&self, number: u64) -> Result<u64> {
        let mut n = number / PER_CLUSTER;
        for r in &self.runs {
            if n < r.len {
                return Ok((r.at.unwrap_or(0) + n) * CLUSTER + number % PER_CLUSTER * RECORD as u64);
            }
            n -= r.len;
        }
        bail!("Kein Platz für weitere Dateieinträge")
    }

    /// Nimmt die Einträge der Reihe nach.
    fn add(&mut self, d: &Disk, b: &[u8]) -> Result<()> {
        self.held.extend(b);
        if self.held.len() == CLUSTER as usize {
            let at = self.at(self.held_at)?;
            self.lane.write(d, at, &self.held)?;
            self.held.clear();
            self.held_at += PER_CLUSTER;
        }
        Ok(())
    }
}

pub struct Fresh {
    dev: File,
    s: Store,
    items: Vec<Item>,
    /// Ordner und Dateien nach Pfad, für das, was noch kommt.
    paths: HashMap<String, u32>,
    links: HashSet<String>,
    /// Kennungen, die es schon gibt. Jede darf nur einmal vorkommen.
    known: HashSet<Vec<u8>>,
    secure: Secure,
    upper: Vec<u16>,
    old: Vec<Old>,
    mft: Vec<Run>,
    zone: (u64, u64),
    bitmap: Vec<Run>,
    given_back: Vec<Run>,
    root_rights: bool,
}

impl Fresh {
    pub fn new(path: &Path) -> Result<Self> {
        let dev = OpenOptions::new().read(true).write(true).open(path)?;
        let mut boot = [0; 512];
        dev.read_exact_at(&mut boot, 0)?;
        ensure!(&boot[3..11] == b"NTFS    ", "kein NTFS");
        let (sector, per) = (u64::from(u16_at(&boot, 11)?), u64::from(boot[13]));
        ensure!(sector * per == CLUSTER && boot[64] == 0xf6 && boot[68] == 1 && sector == 512, "ungewohnte Clustergröße");
        let total = u64_at(&boot, 40)? / per;
        let at = u64_at(&boot, 48)?;
        let first = |n: u64| -> Result<Old> {
            let mut b = vec![0; RECORD];
            dev.read_exact_at(&mut b, at * CLUSTER + n * RECORD as u64)?;
            Old::parse(b)
        };
        let table = first(0)?;
        let Some(Body::Runs { runs: mft, size }) = table.get(DATA, "").cloned() else { bail!("NTFS beschädigt") };
        ensure!(mft.len() == 1, "NTFS ist nicht frisch formatiert");
        let count = size / RECORD as u64;
        let old: Vec<_> = (0..count).map(first).collect::<Result<_>>()?;
        ensure!(old.iter().skip(27).all(|o| o.flags & 1 == 0), "NTFS ist nicht leer");
        let upper = read(&dev, old[UPCASE as usize].get(DATA, "").context("$UpCase fehlt")?)?;
        let upper: Vec<_> = upper.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        ensure!(upper.len() == 1 << 16, "$UpCase ist unvollständig");

        let map = old[6].get(DATA, "").context("$Bitmap fehlt")?;
        let Body::Runs { runs: bitmap, .. } = map.clone() else { bail!("$Bitmap fehlt") };
        let map = read(&dev, map)?;
        let taken = |c: u64| map.get((c / 8) as usize).is_none_or(|b| b >> (c % 8) & 1 == 1);
        // Hinter der Tabelle der Dateieinträge bleibt Platz, damit sie am Stück wächst
        let from = at + clusters(&mft);
        let mut end = from;
        while end < (from + total / 8).min(total) && !taken(end) {
            end += 1;
        }
        let zone = (from, end);
        let mut areas: Vec<(u64, u64)> = vec![];
        let mut c = 0;
        while c < total {
            if c % 8 == 0 && map.get((c / 8) as usize) == Some(&0xff) {
                c += 8;
                continue;
            }
            if !taken(c) && !(zone.0..zone.1).contains(&c) {
                match areas.last_mut() {
                    Some(a) if a.1 == c => a.1 += 1,
                    _ => areas.push((c, c + 1)),
                }
            }
            c += 1;
        }
        // Zuerst hinter der Zone, dann davor
        areas.sort_by_key(|a| a.0 < zone.0);

        let sds = read(&dev, old[SECURE as usize].get(DATA, "$SDS").context("$Secure fehlt")?)?;
        let mut secure = Secure { known: HashMap::new(), stream: vec![], heads: vec![], next: 0x100 };
        let mut n = 0;
        while let Ok(len @ 21..) = u32_at(&sds, n + 16) {
            let sd = sds.get(n + 20..n + len as usize).context("$Secure beschädigt")?;
            let id = u32_at(&sds, n + 4)?;
            secure.put(id, sd);
            secure.next = secure.next.max(id + 1);
            n = (n + len as usize).next_multiple_of(16);
        }

        let direct = OpenOptions::new().write(true).custom_flags(OFlags::DIRECT.bits() as i32).open(path);
        // Nicht jedes Dateisystem kann das, etwa für ein Abbild im Arbeitsspeicher
        let disk = Disk::new(direct.or_else(|_| OpenOptions::new().write(true).open(path))?);
        Ok(Self {
            dev,
            s: Store { disk, free: Free { areas, used: vec![] }, lane: Lane::default() },
            items: vec![Item { dir: true, ..Item::default() }],
            paths: HashMap::from([(String::new(), 0)]),
            links: HashSet::new(),
            known: HashSet::new(),
            secure,
            upper,
            old,
            mft,
            zone,
            bitmap,
            given_back: vec![],
            root_rights: false,
        })
    }

    /// Nummer des Dateieintrags samt Zähler. Der erste Eintrag ist der Ordner,
    /// den es schon gibt.
    fn reference(&self, item: u32) -> u64 {
        if item == 0 { ROOT_DIR | ROOT_DIR << 48 } else { (self.first() + u64::from(item) - 1) | 1 << 48 }
    }

    /// Der erste neue Eintrag, er beginnt einen Cluster.
    fn first(&self) -> u64 {
        (self.old.len() as u64).next_multiple_of(PER_CLUSTER)
    }

    fn names(&self, n: &Node) -> Result<Vec<Name>> {
        let (dir, name) = n.path.rsplit_once('/').unwrap_or(("", &n.path));
        let parent = *self.paths.get(dir).with_context(|| format!("Ordner {dir} fehlt"))?;
        ensure!(self.items[parent as usize].dir && !self.links.contains(dir), "unzulässiger Pfad im Backup, übersprungen");
        ensure!(!self.paths.contains_key(&n.path), "gibt es schon");
        let own = utf16(name);
        ensure!(plain(name) && !name.contains(['\\', ':']), "unzulässiger Pfad im Backup, übersprungen");
        ensure!((1..=255).contains(&own.len()) && !own.contains(&0), "Name ist ungültig");
        if needs_short(&n.path, &n.short) {
            let dos = utf16(&n.short);
            ensure!(dos.len() <= 12, "kurzer Name ist ungültig");
            return Ok(vec![Name { parent, name: own, space: 1 }, Name { parent, name: dos, space: 2 }]);
        }
        Ok(vec![Name { parent, name: own, space: 0 }])
    }

    fn upper(&self, name: &[u16]) -> Vec<u16> {
        name.iter().map(|c| self.upper[usize::from(*c)]).collect()
    }

    /// Schreibt einen Dateieintrag. Was nicht hineinpasst, kommt in weitere.
    fn record(&mut self, t: &mut Table, number: u64, old: Old) -> Result<Vec<u8>> {
        const ROOM: usize = RECORD - 56 - 8;
        let Old { sequence, links, flags, mut attrs } = old;
        attrs.sort_by_key(|a| (a.kind, self.upper(&a.name)));
        let size = |a: &Attr| a.parts().iter().map(|p| p.1.len()).sum::<usize>();
        let mut total: usize = attrs.iter().map(size).sum();
        while total > ROOM {
            // Zuerst größeren Inhalt auslagern
            let big = |a: &&mut Attr| matches!(&a.body, Body::Here(b) if b.len() > 64) && [DATA, REPARSE, EA].contains(&a.kind);
            let Some(a) = attrs.iter_mut().filter(big).max_by_key(|a| a.body.size()) else { break };
            total -= size(a);
            if let Body::Here(b) = &a.body {
                a.body = self.s.outside(b)?;
            }
            total += size(a);
        }
        let all: Vec<_> = attrs.iter().flat_map(|a| a.parts().into_iter().map(move |p| (a, p.0, p.1))).collect();
        if total <= ROOM {
            let parts: Vec<_> = all.iter().map(|p| &p.2[..]).collect();
            return Ok(record(number, sequence, links, flags, 0, &parts));
        }
        let own = number | u64::from(sequence) << 48;
        let stays = |kind: u32| [INFO, ROOT].contains(&kind);
        let (mut list, mut here): (Vec<u8>, Vec<(u32, &[u8])>) = (vec![], vec![]);
        let mut more: Vec<Vec<&[u8]>> = vec![];
        let first = t.next;
        for (a, vcn, b) in &all {
            let (place, instance) = if stays(a.kind) {
                here.push((a.kind, b));
                // Die Liste selbst kommt gleich nach den ersten Angaben
                (own, here.len() - 1 + usize::from(a.kind > LIST))
            } else {
                let room = |r: &&mut Vec<&[u8]>| r.iter().map(|b| b.len()).sum::<usize>() + b.len() <= ROOM;
                // Zwei Teile desselben Inhalts dürfen nicht im selben Eintrag stehen
                if *vcn > 0 || more.last_mut().filter(room).is_none() {
                    more.push(vec![]);
                }
                let r = more.last_mut().context("nie leer")?;
                r.push(b);
                let n = r.len() - 1;
                ((first + more.len() as u64 - 1) | 1 << 48, n)
            };
            let from = list.len();
            list.extend(a.kind.to_le_bytes());
            list.extend([0, 0, a.name.len() as u8, 26]);
            list.extend(vcn.to_le_bytes());
            list.extend(place.to_le_bytes());
            list.extend((instance as u16).to_le_bytes());
            list.extend(bytes(&a.name));
            list.resize(from + (list.len() - from).next_multiple_of(8), 0);
            let len = (list.len() - from) as u16;
            put(&mut list, from + 4, &len.to_le_bytes());
        }
        let left = ROOM - here.iter().map(|h| h.1.len()).sum::<usize>();
        let body = if list.len() + 24 <= left { Body::Here(list) } else { self.s.outside(&list)? };
        let list = Attr { kind: LIST, name: vec![], body }.parts();
        here.push((LIST, &list[0].1));
        here.sort_by_key(|h| h.0);
        ensure!(here.iter().map(|h| h.1.len()).sum::<usize>() <= ROOM, "Dateieintrag ist zu groß");
        t.next += more.len() as u64;
        t.extra.extend(more.iter().enumerate().map(|(i, r)| record(first + i as u64, 1, 0, 1, own, r)));
        let parts: Vec<_> = here.iter().map(|h| h.1).collect();
        Ok(record(number, sequence, links, flags, 0, &parts))
    }

    /// Baut am Schluss alles zusammen, was die Dateien auffindbar macht. Vorher
    /// ist das Volume leer.
    pub fn build(&mut self) -> Result<()> {
        let items = std::mem::take(&mut self.items);
        self.paths = HashMap::new();
        let first = self.first();

        let mut inside: Vec<Vec<(u32, u32)>> = vec![vec![]; items.len()];
        for (i, item) in items.iter().enumerate() {
            for (n, name) in item.names.iter().enumerate() {
                inside[name.parent as usize].push((i as u32, n as u32));
            }
        }
        // Großzügig, der Rest geht zurück
        let most = items.len() as u64 + items.len() as u64 / 4 + 4096;
        let mut areas = std::mem::take(&mut self.s.free.areas);
        areas.insert(0, self.zone);
        let mut table = Free { areas, used: vec![] };
        let new = table.take(most.div_ceil(PER_CLUSTER))?;
        self.s.free.areas = table.areas;
        let mut t = Table {
            runs: self.mft.clone(),
            next: first + items.len() as u64 - 1,
            lane: Lane::default(),
            held: vec![],
            held_at: first,
            extra: vec![],
        };
        new.iter().for_each(|r| push(&mut t.runs, *r));

        let mut root = None;
        let (mut reparse, mut objects) = (vec![], vec![]);
        for (i, it) in items.iter().enumerate() {
            let own = self.reference(i as u32);
            let mut attrs = it.attrs.clone();
            if it.dir {
                attrs.extend(self.folder(&items, &inside[i], i == 0)?);
            }
            for n in &it.names {
                attrs.push(Attr::here(NAME, "", it.name(n, self.reference(n.parent))));
            }
            if it.tag != 0 {
                reparse.push([&it.tag.to_le_bytes()[..], &own.to_le_bytes()].concat());
            }
            if let Some(Body::Here(b)) = attrs.iter_mut().find(|a| a.kind == OBJECT).map(|a| &mut a.body) {
                // Der Rest der Kennung steht nur im Verzeichnis
                let mut rest = b.split_off(16);
                rest.resize(48, 0);
                objects.push((b.clone(), [&own.to_le_bytes()[..], &rest].concat()));
            }
            if i == 0 {
                root = Some((it.info(), attrs));
                continue;
            }
            attrs.push(Attr::here(INFO, "", it.info()));
            let old = Old { sequence: 1, links: it.names.len() as u16, flags: if it.dir { 3 } else { 1 }, attrs };
            let b = self.record(&mut t, own & 0xffff_ffff_ffff, old)?;
            t.add(&self.s.disk, &b)?;
        }

        // Der oberste Ordner
        let (info, attrs) = root.context("oberster Ordner fehlt")?;
        let mut old = self.take_old(ROOT_DIR);
        self.given_back.extend(old.remove(&[ROOT, BLOCKS, BITMAP], "$I30"));
        if self.root_rights {
            self.given_back.extend(old.remove(&[INFO, SECURITY], ""));
            old.attrs.push(Attr::here(INFO, "", info));
        }
        old.attrs.extend(attrs);
        let mut system = vec![(ROOT_DIR, self.record(&mut t, ROOT_DIR, old)?)];

        // Rechte
        let mut old = self.take_old(SECURE);
        self.given_back.extend(old.remove(&[DATA], "$SDS"));
        for n in ["$SDH", "$SII"] {
            self.given_back.extend(old.remove(&[ROOT, BLOCKS, BITMAP], n));
        }
        old.attrs.push(Attr { kind: DATA, name: utf16("$SDS"), body: self.s.outside(&self.secure.whole())? });
        let mut heads = std::mem::take(&mut self.secure.heads);
        heads.sort_by_key(|h| u32_at(h, 4).unwrap_or(0));
        let by_id = heads.iter().map(|h| view(&h[4..8], h, 20)).collect();
        old.attrs.extend(index(&mut self.s, "$SII", 0, 0x10, 160, by_id)?);
        heads.sort_by_key(|h| (u32_at(h, 0).unwrap_or(0), u32_at(h, 4).unwrap_or(0)));
        let by_hash = heads.iter().map(|h| view(&h[..8], &[&h[..], b"I\0I\0"].concat(), 20)).collect();
        old.attrs.extend(index(&mut self.s, "$SDH", 0, 0x12, 160, by_hash)?);
        system.push((SECURE, self.record(&mut t, SECURE, old)?));

        // Verweise und Kennungen stehen noch einmal in eigenen Verzeichnissen
        let words = |b: &[u8]| -> Vec<u32> { b.as_chunks().0.iter().map(|c| u32::from_le_bytes(*c)).collect() };
        reparse.sort_by_key(|k| words(k));
        objects.sort_by_key(|o| words(&o.0));
        let views = [
            ("$Reparse", "$R", reparse.iter().map(|k| view(k, &[], 0)).collect::<Vec<_>>()),
            ("$ObjId", "$O", objects.iter().map(|(k, d)| view(k, d, 56)).collect()),
        ];
        for (file, name, entries) in views {
            if entries.is_empty() {
                continue;
            }
            let wanted = utf16(file);
            let is = |o: &Old| {
                o.attrs.iter().any(|a| {
                    a.kind == NAME && matches!(&a.body, Body::Here(b) if b.get(66..) == Some(&bytes(&wanted)) && b[0] == EXTEND as u8)
                })
            };
            let number = self.old.iter().position(is).with_context(|| format!("{file} fehlt"))? as u64;
            let mut old = self.take_old(number);
            self.given_back.extend(old.remove(&[ROOT, BLOCKS, BITMAP], name));
            old.attrs.extend(index(&mut self.s, name, 0, 0x13, 160, entries)?);
            system.push((number, self.record(&mut t, number, old)?));
        }

        // Die weiteren Einträge und leere bis zur nächsten Grenze
        for b in std::mem::take(&mut t.extra) {
            t.add(&self.s.disk, &b)?;
        }
        let used = t.next;
        while !t.next.is_multiple_of(64) {
            t.add(&self.s.disk, &record(t.next, 1, 0, 0, 0, &[]))?;
            t.next += 1;
        }
        t.lane.flush(&self.s.disk)?;

        // Die Tabelle selbst
        let mut left = t.next / PER_CLUSTER;
        let mut runs = vec![];
        for r in &t.runs {
            let len = r.len.min(left);
            left -= len;
            if len > 0 {
                runs.push(Run { len, ..*r });
            }
            if len < r.len {
                self.given_back.push(Run { at: r.at.map(|a| a + len), len: r.len - len });
            }
        }
        let mut old = self.take_old(0);
        let map = read(&self.dev, old.get(BITMAP, "").context("Verzeichnis der Dateieinträge fehlt")?)?;
        self.given_back.extend(old.remove(&[BITMAP], ""));
        old.remove(&[DATA], "");
        let mut map = map[..(first as usize / 8).min(map.len())].to_vec();
        map.resize(t.next as usize / 8, 0);
        (first..used).for_each(|n| map[(n / 8) as usize] |= 1 << (n % 8));
        (0..first).filter(|n| self.known_used(*n)).for_each(|n| map[(n / 8) as usize] |= 1 << (n % 8));
        old.attrs.push(Attr { kind: BITMAP, name: vec![], body: self.s.outside(&map)? });
        old.attrs.push(Attr { kind: DATA, name: vec![], body: Body::Runs { runs, size: t.next * RECORD as u64 } });
        let before = t.next;
        // Am Ende des letzten Clusters, den es schon gab
        system.extend((self.old.len() as u64..first).map(|n| (n, record(n, 1, 0, 0, 0, &[]))));
        system.push((0, self.record(&mut t, 0, old)?));
        ensure!(t.next == before, "Tabelle der Dateieinträge ist zu zerstückelt");
        self.s.lane.flush(&self.s.disk)?;
        self.s.disk.finish()?;

        // Ab hier ist es ein anderes Volume, deshalb erst jetzt
        let taken: Vec<_> = self.s.free.used.iter().chain(&table.used).map(|&(from, to)| (from, to - from, true)).collect();
        let back: Vec<_> = self.given_back.iter().filter_map(|r| Some((r.at?, r.len, false))).collect();
        for (from, len, on) in taken.into_iter().chain(back) {
            self.mark(from, len, on)?;
        }
        let Some(Body::Runs { runs: mirror, .. }) = self.old[1].get(DATA, "").cloned() else { bail!("$MFTMirr fehlt") };
        for (n, b) in system {
            self.dev.write_all_at(&b, t.at(n)?)?;
            if n < 4 {
                self.dev.write_all_at(&b, mirror[0].at.unwrap_or(0) * CLUSTER + n * RECORD as u64)?;
            }
        }
        self.dev.sync_all()?;
        Ok(())
    }

    fn known_used(&self, n: u64) -> bool {
        n < 16 || self.old.get(n as usize).is_some_and(|o| o.flags & 1 == 1)
    }

    fn take_old(&mut self, n: u64) -> Old {
        let o = &mut self.old[n as usize];
        Old { sequence: o.sequence, links: o.links, flags: o.flags, attrs: std::mem::take(&mut o.attrs) }
    }

    /// Inhalt eines Ordners. Im obersten stehen auch die Dateien von NTFS.
    fn folder(&mut self, items: &[Item], inside: &[(u32, u32)], top: bool) -> Result<Vec<Attr>> {
        // Name in Großbuchstaben, Name, Datei, Eintrag
        type One = (Vec<u16>, Vec<u16>, u64, Vec<u8>);
        let mut all: Vec<One> = vec![];
        for (i, n) in inside {
            let item = &items[*i as usize];
            let name = &item.names[*n as usize];
            all.push((self.upper(&name.name), name.name.clone(), self.reference(*i), item.name(name, self.reference(name.parent))));
        }
        if top {
            for (n, o) in self.old.iter().enumerate() {
                for a in o.attrs.iter().filter(|a| a.kind == NAME) {
                    if let Body::Here(b) = &a.body
                        && u64_at(b, 0)? & 0xffff_ffff_ffff == ROOT_DIR
                    {
                        let name: Vec<_> = b[66..].as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                        all.push((self.upper(&name), name, n as u64 | u64::from(o.sequence) << 48, b.clone()));
                    }
                }
            }
        }
        all.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let entries = all.iter().map(|e| entry(e.2.to_le_bytes(), &e.3, &[])).collect();
        index(&mut self.s, "$I30", NAME, 1, 420, entries)
    }

    /// Trägt Cluster als belegt oder frei ein.
    fn mark(&self, from: u64, len: u64, on: bool) -> Result<()> {
        let (mut bit, end) = (from, from + len);
        while bit < end {
            let page = bit / 8 / CLUSTER;
            let stop = end.min((page + 1) * 8 * CLUSTER);
            let mut n = page;
            let at = self
                .bitmap
                .iter()
                .find_map(|r| {
                    if n < r.len {
                        Some(r.at? + n)
                    } else {
                        n -= r.len;
                        None
                    }
                })
                .context("$Bitmap zu kurz")?;
            let mut b = vec![0; CLUSTER as usize];
            self.dev.read_exact_at(&mut b, at * CLUSTER)?;
            for c in bit..stop {
                let c = c % (8 * CLUSTER);
                let (byte, mask) = ((c / 8) as usize, 1 << (c % 8));
                if on { b[byte] |= mask } else { b[byte] &= !mask }
            }
            self.dev.write_all_at(&b, at * CLUSTER)?;
            bit = stop;
        }
        Ok(())
    }
}

/// Auf der Platte steht die Zeit der letzten Änderung am Eintrag vor der des
/// letzten Zugriffs.
fn stored(mut t: Vec<u8>) -> Vec<u8> {
    let (a, b) = t[16..].split_at_mut(8);
    a.swap_with_slice(b);
    t
}

/// Was von einer Datei ankommt.
struct Arriving<'a> {
    s: &'a mut Store,
    data: Option<Incoming>,
    streams: Vec<(String, Incoming)>,
    extras: Extras,
}

impl Parts for Arriving<'_> {
    fn begin(&mut self, id: u32, name: &[u8], _: u64) -> Result<u32> {
        if id == NAMED {
            self.streams.push((stream_name(name)?, Incoming::default()));
        }
        Ok(id)
    }

    fn seek(&mut self, at: u64) -> Result<()> {
        self.data.as_mut().context("Ordner mit Inhalt")?.seek(self.s, at)
    }

    fn body(&mut self, id: u32, b: &[u8]) -> Result<()> {
        match id {
            MAIN | SPARSE_BLOCK => self.data.as_mut().context("Ordner mit Inhalt")?.write(self.s, b),
            NAMED => self.streams.last_mut().context("Datenstrom beschädigt")?.1.write(self.s, b),
            _ => {
                self.extras.add(id, b);
                Ok(())
            }
        }
    }
}

/// Angaben zu den Zusatzattributen: Länge ohne Lücken, wie viele Pflicht sind,
/// Länge mit Lücken.
fn ea_info(b: &[u8]) -> Result<(u16, Vec<u8>)> {
    let (mut packed, mut need, mut at) = (0, 0u16, 0);
    while at < b.len() {
        packed += 5 + usize::from(b[at + 5]) + usize::from(u16_at(b, at + 6)?);
        need += u16::from(b[at + 4] >> 7);
        at += u32_at(b, at)? as usize;
    }
    let packed = u16::try_from(packed).context("Zusatzattribute sind zu groß")?;
    Ok((packed, [&packed.to_le_bytes()[..], &need.to_le_bytes(), &(b.len() as u32).to_le_bytes()].concat()))
}

impl Fresh {
    /// Übernimmt Rechte und alles, was sonst zu einer Datei gehört. Was nicht
    /// geht, fehlt danach und wird gemeldet.
    fn extras(&mut self, item: &mut Item, e: Extras) -> Result<()> {
        let mut bad = None;
        let sd = &e.rights;
        if sd.len() >= 20 && sd[0] == 1 && sd[3] & 0x80 != 0 && sd.len() < 1 << 17 {
            item.rights = self.secure.add(sd);
        } else {
            item.rights = 0x101; // nur für Administratoren
            if !sd.is_empty() {
                bad = Some(anyhow!("acl nicht übernommen"));
            }
        }
        match extra(&e.extra).context("Zusatzattribute beschädigt").and_then(|b| Ok((ea_info(&b)?, b))) {
            Ok((_, b)) if b.is_empty() => {}
            Ok(((packed, info), b)) => {
                item.ea = packed;
                item.attrs.extend([Attr::here(EA_INFO, "", info), Attr::here(EA, "", b)]);
            }
            Err(e) => bad = Some(e),
        }
        if e.object.len() >= 16 && self.known.insert(e.object[..16].to_vec()) {
            item.attrs.push(Attr::here(OBJECT, "", e.object[..e.object.len().min(64)].to_vec()));
        }
        if e.reparse.len() >= 8 && e.reparse.len() <= 16 << 10 {
            item.tag = u32_at(&e.reparse, 0)?;
            item.attrib |= LINKED;
            item.attrs.push(Attr::here(REPARSE, "", e.reparse));
        } else if !e.reparse.is_empty() {
            bad = Some(anyhow!("reparse_data nicht übernommen"));
        }
        bad.map_or(Ok(()), Err)
    }
}

impl Sink for Fresh {
    fn write(&mut self, n: &Node, content: Fill) -> Result<()> {
        let top = n.path.is_empty();
        ensure!(!top || n.kind == Kind::Dir, "unzulässiger Pfad im Backup, übersprungen");
        let names = if top { vec![] } else { self.names(n)? };
        if n.kind == Kind::Hardlink {
            let to =
                *self.paths.get(&n.link).filter(|i| !self.items[**i as usize].dir).with_context(|| format!("Hardlink auf {}", n.link))?;
            self.items[to as usize].names.extend(names);
            self.paths.insert(n.path.clone(), to);
            return Ok(());
        }
        ensure!(matches!(n.kind, Kind::Dir | Kind::File), "gibt es in Backups von Windows nicht");
        let dir = n.kind == Kind::Dir;
        let mut p =
            Parser::new(Arriving { s: &mut self.s, data: (!dir).then(Incoming::default), streams: vec![], extras: Extras::default() });
        let done = content(&mut p).and_then(|()| p.complete());
        let Arriving { data, streams, extras, .. } = p.to;
        if let Err(e) = done {
            let runs = data.into_iter().chain(streams.into_iter().map(|s| s.1)).flat_map(|i| i.runs);
            self.given_back.extend(runs);
            return Err(e);
        }
        let mut item = Item { dir, times: stored(times(n)), attrib: n.mode & SETTABLE, names, ..Item::default() };
        if let Some(d) = data {
            item.attrs.push(Attr { kind: DATA, name: vec![], body: d.finish(&mut self.s, n.size.max(0) as u64)? });
        }
        for (name, s) in streams {
            item.attrs.push(Attr { kind: DATA, name: utf16(&name), body: s.finish(&mut self.s, 0)? });
        }
        if item.attrs.iter().any(|a| a.body.holes()) {
            item.attrib |= SPARSE;
        }
        let r = self.extras(&mut item, extras);
        if top {
            self.root_rights = true;
            item.attrib |= 0x6; // versteckt und System, sonst meldet Windows einen Fehler
            self.items[0] = item;
            return r;
        }
        if item.tag != 0 {
            self.links.insert(n.path.clone());
        }
        self.paths.insert(n.path.clone(), u32::try_from(self.items.len())?);
        self.items.push(item);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_runs() {
        assert_eq!(
            (short(0), short(127), short(128), short(-128), short(-129)),
            (vec![0], vec![127], vec![128, 0], vec![128], vec![127, 255])
        );
        let all = [Run { at: Some(1000), len: 5 }, Run { at: None, len: 300 }, Run { at: Some(20), len: 1 }];
        let one = pairs(&all, 600);
        assert_eq!((one.len(), one[0].0), (1, 306));
        assert_eq!(runs(&one[0].1).unwrap(), all);
        // Jeder Teil steht für sich
        let many = pairs(&all, 6);
        assert_eq!(many.iter().map(|p| p.0).sum::<u64>(), 306);
        assert_eq!(many.iter().flat_map(|p| runs(&p.1).unwrap()).collect::<Vec<_>>(), all);
    }

    #[test]
    fn order_of_times() {
        let n = Node { btime: 100, mtime: 200, ctime: 300, atime: 400, ..Node::default() };
        let t: Vec<_> = stored(times(&n)).as_chunks().0.iter().map(|t| i64::from_le_bytes(*t) - super::super::EPOCH).collect();
        assert_eq!(t, [1, 2, 3, 4]);
    }

    /// Füllt ein kleines NTFS und liest es mit den Programmen von ntfs-3g.
    #[test]
    fn whole_volume() {
        use std::process::Command;
        let img = std::env::temp_dir().join(format!("bastion-frisch-{}", std::process::id()));
        File::create(&img).unwrap().set_len(256 << 20).unwrap();
        let to = img.to_string_lossy().into_owned();
        let run = |cmd: &str, args: &[&str]| Command::new(cmd).args(args).output().map(|o| (o.status.success(), o.stdout));
        if run("mkfs.ntfs", &["-Q", "-q", "-F", &to]).is_err() {
            std::fs::remove_file(&img).unwrap();
            return; // gibt es hier nicht
        }
        let stream = |id: u32, name: &str, data: &[u8]| {
            let name = bytes(&utf16(name));
            [&[id, 0, data.len() as u32, 0, name.len() as u32].map(u32::to_le_bytes).concat()[..], &name, data].concat()
        };
        let mut f = Fresh::new(&img).unwrap();
        let mut put = |path: &str, kind: Kind, link: &str, size: i64, b: &[u8]| {
            let n = Node { path: path.into(), kind, link: link.into(), size, ..Node::default() };
            f.write(&n, &mut |c| b.chunks(1000).try_for_each(|p| c.write_all(p)))
        };
        put("", Kind::Dir, "", 0, &[]).unwrap();
        put("viele", Kind::Dir, "", 0, &[]).unwrap();
        for i in 0..5000 {
            let text = format!("Inhalt {i}");
            put(&format!("viele/Eintrag Nummer {i}.txt"), Kind::File, "", text.len() as i64, &stream(MAIN, "", text.as_bytes())).unwrap();
        }
        let big: Vec<_> = (0..3_000_001u32).map(|i| ((i * 7) >> 3) as u8).collect();
        put("groß.bin", Kind::File, "", big.len() as i64, &[stream(MAIN, "", &big), stream(NAMED, ":info:$DATA", b"daneben")].concat())
            .unwrap();
        // Tausend Lücken und fünfzig Namen passen nicht in einen Dateieintrag
        let block = |at: u64| stream(SPARSE_BLOCK, "", &[&at.to_le_bytes()[..], &[7; 4096]].concat());
        let comb: Vec<_> = (0..1000).flat_map(|i| block(i * 32 * 4096)).collect();
        put("kamm", Kind::File, "", 1000 * 32 * 4096, &comb).unwrap();
        for i in 0..50 {
            put(&format!("viele/weiterer langer Name für den Kamm {i}"), Kind::Hardlink, "kamm", 0, &[]).unwrap();
        }
        // Halbe Dateien und unzulässige Pfade gibt es danach nicht
        assert!(put("halb", Kind::File, "", 9, &stream(MAIN, "", &big)[..70_000]).is_err());
        for bad in ["../x", "fehlt/x", "groß.bin", "groß.bin/x", "a:b", "a\\b"] {
            assert!(put(bad, Kind::File, "", 0, &[]).is_err(), "{bad}");
        }
        f.build().unwrap();

        let cat = |path: &str, more: &[&str]| run("ntfscat", &[more, &[&*to, path]].concat()).unwrap().1;
        assert!(cat("groß.bin", &[]) == big);
        assert_eq!(cat("groß.bin", &["-n", "info"]), b"daneben");
        assert_eq!(
            (cat("viele/Eintrag Nummer 0.txt", &[]), cat("viele/Eintrag Nummer 4999.txt", &[])),
            (b"Inhalt 0".to_vec(), b"Inhalt 4999".to_vec())
        );
        for name in ["kamm", "viele/weiterer langer Name für den Kamm 49"] {
            let k = cat(name, &[]);
            assert!(
                k.len() == 1000 * 32 * 4096
                    && k.chunks(4096).enumerate().all(|(i, b)| b.iter().all(|b| *b == if i % 32 == 0 { 7 } else { 0 })),
                "{name}"
            );
        }
        let names = |path: &str| String::from_utf8(run("ntfsls", &["-p", path, &to]).unwrap().1).unwrap().lines().count();
        // Mit dem Ordner selbst als `.`
        assert_eq!((names("/"), names("/viele")), (3, 5051));
        std::fs::remove_file(&img).unwrap();
    }

    #[test]
    fn protected() {
        let mut b: Vec<_> = (0..1024u32).map(|i| i as u8).collect();
        put(&mut b, 4, &[48, 0, 3, 0]);
        let old = b.clone();
        protect(&mut b, 48);
        assert_ne!(b[510..], old[510..]);
        unprotect(&mut b).unwrap();
        assert_eq!(b[54..], old[54..]);
    }

    #[test]
    fn rights_once() {
        let mut s = Secure { known: HashMap::new(), stream: vec![], heads: vec![], next: 0x100 };
        let sd = |i: u32| [&i.to_le_bytes()[..], &[7; 1000]].concat();
        let ids: Vec<_> = (0..600).map(|i| s.add(&sd(i % 300))).collect();
        assert_eq!((ids[0], ids[299], ids[300], s.heads.len()), (0x100, 0x100 + 299, 0x100, 300));
        // Jeder Eintrag steht dort, wo sein Kopf es sagt, und noch einmal dahinter
        let all = s.whole();
        for h in &s.heads {
            let at = u64_at(h, 8).unwrap() as usize;
            assert_eq!(all[at..at + 20], *h);
            assert_eq!(all[at..at + 1024], all[at + HALF..at + HALF + 1024]);
        }
    }
}
