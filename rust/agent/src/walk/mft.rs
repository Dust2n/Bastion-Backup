//! Liest einzelne Ströme direkt von einer Partition mit NTFS: gepackte
//! Systemdateien und Lücken gibt `ntfs-3g` nicht heraus. Dazu eine Korrektur
//! an großen Ordnern, die es angelegt hat.

use rustix::fs::OFlags;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

pub const DATA: u32 = 0x80;
const LIST: u32 = 0x20;
const BITMAP: u32 = 0xb0;
const END: u32 = 0xffff_ffff;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "NTFS beschädigt")
}

fn int(b: &[u8], at: usize, n: usize) -> io::Result<u64> {
    let b = b.get(at..at + n).ok_or_else(bad)?;
    Ok(b.iter().rev().fold(0, |v, b| v << 8 | u64::from(*b)))
}

/// Zusammenhängendes Stück in Clustern. Ohne `at` ist es eine Lücke.
#[derive(Debug, Clone, PartialEq)]
struct Run {
    first: u64,
    len: u64,
    at: Option<u64>,
}

fn runs(mut b: &[u8], mut first: u64) -> io::Result<Vec<Run>> {
    let (mut out, mut lcn) = (vec![], 0i64);
    while let Some((&head, rest)) = b.split_first().filter(|(h, _)| **h != 0) {
        let (n, m) = (usize::from(head & 15), usize::from(head >> 4));
        if n == 0 || n > 8 || m > 8 {
            return Err(bad());
        }
        let len = int(rest, 0, n)?;
        let at = if m == 0 {
            None
        } else {
            let shift = 64 - 8 * m as u32;
            lcn = lcn.wrapping_add((int(rest, n, m)? << shift) as i64 >> shift);
            Some(u64::try_from(lcn).map_err(|_| bad())?)
        };
        out.push(Run { first, len, at });
        first = first.checked_add(len).ok_or_else(bad)?;
        b = &rest[n + m..];
    }
    Ok(out)
}

enum Data {
    Here(Vec<u8>),
    Runs(Vec<Run>),
}

/// Ein Strom einer Datei.
pub struct Stream {
    pub size: u64,
    /// Gepackt oder verschlüsselt: Nur die Größe ist bekannt.
    pub closed: bool,
    /// Dahinter gilt alles als Null.
    valid: u64,
    data: Data,
}

/// Ein Stück eines Stroms in einem Datensatz.
struct Attribute<'a> {
    kind: u32,
    name: &'a [u8],
    b: &'a [u8],
    /// Wo es im Datensatz beginnt.
    at: usize,
}

pub struct Volume {
    dev: File,
    cluster: u64,
    record: usize,
    mft: Stream,
}

/// Prüft und ersetzt die letzten Bytes jedes Sektors.
fn fixup(b: &mut [u8]) -> io::Result<()> {
    let (at, n) = (int(b, 4, 2)? as usize, int(b, 6, 2)? as usize);
    if !b.starts_with(b"FILE") || n == 0 || at + 2 * n > b.len() || (n - 1) * 512 != b.len() {
        return Err(bad());
    }
    for i in 1..n {
        let end = i * 512 - 2;
        if b[end..end + 2] != b[at..at + 2] {
            return Err(bad());
        }
        b.copy_within(at + 2 * i..at + 2 * i + 2, end);
    }
    Ok(())
}

fn attributes(b: &[u8]) -> io::Result<Vec<Attribute<'_>>> {
    let (mut out, mut at) = (vec![], int(b, 20, 2)? as usize);
    loop {
        let kind = int(b, at, 4)? as u32;
        if kind == END {
            return Ok(out);
        }
        let len = int(b, at + 4, 4)? as usize;
        let a = b.get(at..at.saturating_add(len)).filter(|a| a.len() >= 24).ok_or_else(bad)?;
        let (n, from) = (2 * usize::from(a[9]), int(a, 10, 2)? as usize);
        out.push(Attribute { kind, name: a.get(from..from + n).ok_or_else(bad)?, b: a, at });
        at += len;
    }
}

impl Stream {
    fn new(a: &Attribute) -> io::Result<Self> {
        let closed = int(a.b, 12, 2)? & 0x40ff != 0;
        if a.b[8] == 0 {
            let (n, at) = (int(a.b, 16, 4)? as usize, int(a.b, 20, 2)? as usize);
            let v = a.b.get(at..at.saturating_add(n)).ok_or_else(bad)?.to_vec();
            return Ok(Self { size: n as u64, closed, valid: n as u64, data: Data::Here(v) });
        }
        let at = int(a.b, 32, 2)? as usize;
        let runs = runs(a.b.get(at..).ok_or_else(bad)?, int(a.b, 16, 8)?)?;
        // Größen stehen nur im ersten Stück
        let first = int(a.b, 16, 8)? == 0;
        let (size, valid) = if first { (int(a.b, 48, 8)?, int(a.b, 56, 8)?) } else { (0, 0) };
        Ok(Self { size, closed, valid, data: Data::Runs(runs) })
    }
}

impl Volume {
    pub fn open(dev: &Path) -> io::Result<Self> {
        Self::new(File::open(dev)?)
    }

    fn new(dev: File) -> io::Result<Self> {
        let mut b = [0; 512];
        dev.read_exact_at(&mut b, 0)?;
        let per = u64::from(b[13]);
        let cluster = int(&b, 11, 2)? * if per > 128 { 1 << (256 - per).min(31) } else { per };
        let per = i64::from(b[64] as i8);
        let record = if per > 0 { per as u64 * cluster } else { 1 << (-per).min(31) };
        if &b[3..7] != b"NTFS" || cluster == 0 || !(512..=65536).contains(&record) {
            return Err(bad());
        }
        let start = Run { first: 0, len: record.div_ceil(cluster), at: Some(int(&b, 48, 8)?) };
        let mft = Stream { size: record, closed: false, valid: record, data: Data::Runs(vec![start]) };
        let mut v = Self { dev, cluster, record: record as usize, mft };
        // Erst das Stück im ersten Datensatz, damit sind die übrigen lesbar
        let own = v.record(0)?;
        v.mft = attributes(&own)?.iter().find(|a| a.kind == DATA).map(Stream::new).ok_or_else(bad)??;
        v.mft = v.find(0, "")?.ok_or_else(bad)?;
        Ok(v)
    }

    fn record(&self, n: u64) -> io::Result<Vec<u8>> {
        let mut b = vec![0; self.record];
        let at = n.checked_mul(self.record as u64).ok_or_else(bad)?;
        if self.read(&self.mft, at, &mut b)? != b.len() {
            return Err(bad());
        }
        fixup(&mut b)?;
        Ok(b)
    }

    /// Der Strom `name` der Datei mit dieser Nummer, leer: ihr Inhalt.
    pub fn find(&self, file: u64, name: &str) -> io::Result<Option<Stream>> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let own = self.record(file)?;
        let all = attributes(&own)?;
        let Some(list) = all.iter().find(|a| a.kind == LIST) else {
            return all.iter().find(|a| a.kind == DATA && a.name == name).map(Stream::new).transpose();
        };
        // Eine Datei in vielen Stücken steht in mehreren Datensätzen
        let list = Stream::new(list)?;
        let mut b = vec![0; usize::try_from(list.size).ok().filter(|n| *n <= 1 << 24).ok_or_else(bad)?];
        self.read(&list, 0, &mut b)?;
        let (mut out, mut at): (Option<Stream>, _) = (None, 0);
        while at + 26 <= b.len() {
            let len = int(&b, at + 4, 2)? as usize;
            let e = b.get(at..at + len).filter(|e| e.len() >= 26).ok_or_else(bad)?;
            at += len;
            let (n, from) = (2 * usize::from(e[6]), usize::from(e[7]));
            if int(e, 0, 4)? as u32 != DATA || e.get(from..from + n) != Some(&name[..]) {
                continue;
            }
            let (first, place) = (int(e, 8, 8)?, int(e, 16, 6)?);
            let other = if place == file { own.clone() } else { self.record(place)? };
            let begins = |a: &Attribute| a.b[8] == 0 || int(a.b, 16, 8).is_ok_and(|v| v == first);
            let part = attributes(&other)?.iter().find(|a| a.kind == DATA && a.name == name && begins(a)).map(Stream::new);
            let part = part.ok_or_else(bad)??;
            match (&mut out, part.data) {
                (None, data) => out = Some(Stream { data, ..part }),
                (Some(Stream { data: Data::Runs(all), .. }), Data::Runs(more)) => all.extend(more),
                _ => return Err(bad()),
            }
        }
        Ok(out)
    }

    fn run<'a>(&self, all: &'a [Run], at: u64) -> io::Result<&'a Run> {
        let c = at / self.cluster;
        let i = all.partition_point(|r| r.first + r.len <= c);
        all.get(i).filter(|r| r.first <= c).ok_or_else(bad)
    }

    /// Wo auf der Platte die Stelle `pos` liegt und wie viel dort folgt. Ohne
    /// Ort ist es eine Lücke.
    fn place(&self, all: &[Run], pos: u64) -> io::Result<(Option<u64>, u64)> {
        let r = self.run(all, pos)?;
        let inside = pos - r.first * self.cluster;
        let at = |lcn: u64| lcn.checked_mul(self.cluster).and_then(|b| b.checked_add(inside)).ok_or_else(bad);
        Ok((r.at.map(at).transpose()?, r.len * self.cluster - inside))
    }

    pub fn read(&self, s: &Stream, at: u64, b: &mut [u8]) -> io::Result<usize> {
        let want = s.size.saturating_sub(at).min(b.len() as u64) as usize;
        let b = &mut b[..want];
        let runs = match &s.data {
            Data::Here(v) => {
                b.copy_from_slice(&v[at as usize..][..want]);
                return Ok(want);
            }
            Data::Runs(_) if s.closed => return Err(io::Error::other("Strom ist gepackt oder verschlüsselt")),
            Data::Runs(r) => r,
        };
        let mut done = 0;
        while done < want {
            let pos = at + done as u64;
            if pos >= s.valid {
                b[done..].fill(0);
                break;
            }
            let (from, left) = self.place(runs, pos)?;
            let n = left.min(s.valid - pos).min((want - done) as u64) as usize;
            let part = &mut b[done..done + n];
            match from {
                None => part.fill(0),
                Some(from) => self.dev.read_exact_at(part, from)?,
            }
            done += n;
        }
        Ok(want)
    }

    /// Wo ab `at` die nächsten Daten stehen, höchstens `most` Bytes.
    pub fn next(&self, s: &Stream, mut at: u64, most: u64) -> io::Result<Option<(u64, u64)>> {
        let Data::Runs(all) = &s.data else { return Ok((at < s.size).then(|| (at, most.min(s.size - at)))) };
        let end = s.size.min(s.valid);
        while at < end {
            let r = self.run(all, at)?;
            let to = ((r.first + r.len) * self.cluster).min(end);
            if r.at.is_some() {
                return Ok(Some((at, most.min(to - at))));
            }
            at = to;
        }
        Ok(None)
    }
}

/// Wächst ein Ordner, verlängert `ntfs-3g` die Belegung seines Index um acht
/// Bytes, beschreibt davon aber nur eines. `chkdsk` hält ihn dann für
/// beschädigt. Schreibt auch die übrigen und liefert, wie viele Ordner das
/// betraf. Das Laufwerk darf nicht eingehängt sein.
pub fn complete_indexes(dev: &Path) -> io::Result<usize> {
    // Nach dem Aushängen gibt `ntfs-3g` das Laufwerk erst einen Moment später frei
    let excl = OFlags::EXCL.bits() as i32;
    let mut tries = 0;
    let dev = loop {
        match OpenOptions::new().read(true).write(true).custom_flags(excl).open(dev) {
            Err(e) if e.kind() == io::ErrorKind::ResourceBusy && tries < 50 => tries += 1,
            r => break r?,
        }
        sleep(Duration::from_millis(200));
    };
    let v = Volume::new(dev)?;
    let mut b = vec![0; (1 << 20) / v.record * v.record];
    let (mut at, mut done) = (0, 0);
    loop {
        let n = v.read(&v.mft, at, &mut b)?;
        for (i, r) in b[..n].chunks_exact_mut(v.record).enumerate() {
            // Unbenutzt oder nie beschrieben
            if !r.starts_with(b"FILE") || r[22] & 1 == 0 || fixup(r).is_err() {
                continue;
            }
            done += v.complete(r, at + (i * v.record) as u64)?;
        }
        at += n as u64;
        if n < b.len() {
            v.dev.sync_all()?;
            return Ok(done);
        }
    }
}

impl Volume {
    /// `at` ist die Stelle des Datensatzes in der Dateitabelle.
    fn complete(&self, record: &[u8], at: u64) -> io::Result<usize> {
        let mut done = 0;
        for a in attributes(record)?.iter().filter(|a| a.kind == BITMAP && !a.name.is_empty()) {
            let s = Stream::new(a)?;
            let Data::Runs(all) = &s.data else { continue };
            if !(1..8).contains(&s.size.saturating_sub(s.valid)) {
                continue;
            }
            for pos in s.valid..s.size {
                let to = self.place(all, pos)?.0.ok_or_else(bad)?;
                self.dev.write_all_at(&[0], to)?;
            }
            // Nur die untere Hälfte: Dahinter können die Prüfbytes des Sektors stehen
            let size = u32::try_from(s.size).map_err(|_| bad())?;
            let Data::Runs(mft) = &self.mft.data else { return Err(bad()) };
            let to = self.place(mft, at + a.at as u64 + 56)?.0.ok_or_else(bad)?;
            self.dev.write_all_at(&size.to_le_bytes(), to)?;
            done += 1;
        }
        Ok(done)
    }
}

/// Liest einen Strom der Reihe nach.
pub struct Reader {
    vol: Arc<Volume>,
    stream: Stream,
    at: u64,
}

impl Reader {
    pub fn new(vol: Arc<Volume>, stream: Stream) -> Self {
        Self { vol, stream, at: 0 }
    }
}

impl Read for Reader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.vol.read(&self.stream, self.at, b)?;
        self.at += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BASTION_TO=… (Laufwerk oder Abbild mit NTFS)
    #[test]
    #[ignore = "braucht ein Laufwerk mit NTFS"]
    fn indexes() {
        let dev = std::env::var("BASTION_TO").unwrap();
        let begun = std::time::Instant::now();
        let n = complete_indexes(Path::new(&dev)).unwrap();
        println!("{n} Ordner, {:.2} s", begun.elapsed().as_secs_f64());
        assert_eq!(complete_indexes(Path::new(&dev)).unwrap(), 0);
    }

    #[test]
    fn mapping() {
        // 0x18 Cluster ab 0x5634, 5 leer, 3 ab 0x5634 - 0x10
        let r = runs(&[0x21, 0x18, 0x34, 0x56, 0x01, 0x05, 0x11, 0x03, 0xf0, 0], 10).unwrap();
        let run = |first, len, at| Run { first, len, at };
        assert_eq!(r, [run(10, 0x18, Some(0x5634)), run(34, 5, None), run(39, 3, Some(0x5624))]);
        for b in [&[0x21, 1][..], &[0x11, 1, 0xff], &[0x10, 1], &[0x99; 20]] {
            assert!(runs(b, 0).is_err());
        }
    }
}
