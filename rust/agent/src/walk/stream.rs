//! Der Strom, den unter Windows `BackupRead` liefert, aus den Angaben auf der
//! Platte.

use super::mft::{Stream, Volume};
use super::wof;
use std::io::{self, Cursor, Read};
use std::sync::Arc;

pub const PACKED: u32 = 0x8000_0017;
pub const DEDUPLICATED: u32 = 0x8000_0013;
/// OneDrive und ähnliche. Dazwischen steht noch eine Ziffer.
pub const CLOUD: u32 = 0x9000_001a;
pub const PACKED_DATA: &str = "WofCompressedData";

pub type Part = Box<dyn Read + Send>;

pub fn int(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

pub fn head(id: u32, attributes: u32, size: u64, name: &str) -> Vec<u8> {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut b = [id.to_le_bytes(), attributes.to_le_bytes()].concat();
    b.extend(size.to_le_bytes());
    b.extend((name.len() as u32).to_le_bytes());
    b.extend(name);
    b
}

/// Auf der Platte steht hinter jedem Zusatzattribut, wo das nächste beginnt.
/// Windows meldet beim letzten 0 und lässt die Auffüllung weg.
pub fn extra(mut b: Vec<u8>) -> Option<Vec<u8>> {
    let mut at = 0;
    loop {
        let next = int(&b, at)? as usize;
        if next == 0 || at + next >= b.len() {
            break;
        }
        at += next;
    }
    let len = 9 + usize::from(*b.get(at + 5)?) + usize::from(u16::from_le_bytes([*b.get(at + 6)?, *b.get(at + 7)?]));
    b.get_mut(at..at + 4)?.fill(0);
    b.truncate(at + len);
    Some(b)
}

/// Rechte in der Reihenfolge von Windows: Besitzer, Gruppe, Zugriffs- und
/// Überwachungsliste. So gleichen sich die Backups beider Wege.
pub fn ordered(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.get(..4)?.to_vec();
    out.resize(20, 0);
    for (field, list) in [(4, false), (8, false), (16, true), (12, true)] {
        let at = int(b, field)? as usize;
        if at == 0 {
            continue;
        }
        let p = b.get(at..)?;
        let len = if list { usize::from(u16::from_le_bytes([*p.get(2)?, *p.get(3)?])) } else { 8 + 4 * usize::from(*p.get(1)?) };
        let to = out.len() as u32;
        out[field..field + 4].copy_from_slice(&to.to_le_bytes());
        out.extend(p.get(..len)?);
    }
    Some(out)
}

pub fn tag(reparse: &[u8]) -> u32 {
    int(reparse, 0).unwrap_or(0)
}

/// So eine Datei kommt als gewöhnliche zurück.
pub fn plain(tag: u32) -> bool {
    tag == PACKED || tag & 0xffff_0fff == CLOUD
}

/// Liest genau so viel, wie im Kopf steht.
pub struct Exact<R> {
    pub r: R,
    pub left: u64,
}

impl<R: Read> Read for Exact<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let most = b.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        if most == 0 {
            return Ok(0);
        }
        let n = self.r.read(&mut b[..most])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// Eine Datei, die Windows gepackt hat.
pub struct Packed {
    vol: Arc<Volume>,
    s: Stream,
    size: u64,
    lzx: bool,
    chunk: u64,
    at: u64,
    held: Cursor<Vec<u8>>,
}

impl Packed {
    /// `reparse`: Verfahren und Größe der Stücke.
    pub fn new(vol: Arc<Volume>, s: Stream, size: u64, reparse: &[u8]) -> io::Result<Self> {
        let (chunk, lzx) = match (int(reparse, 12), int(reparse, 20)) {
            (Some(2), Some(0)) => (4 << 10, false),
            (Some(2), Some(1)) => (32 << 10, true),
            (Some(2), Some(2)) => (8 << 10, false),
            (Some(2), Some(3)) => (16 << 10, false),
            _ => return Err(io::Error::other("unbekannt gepackt, nur das Windows-Rettungssystem kann das lesen")),
        };
        Ok(Self { vol, s, size, lzx, chunk, at: 0, held: Cursor::default() })
    }

    fn part(&self, i: u64) -> io::Result<Vec<u8>> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "gepackte Datei beschädigt");
        // Vorn steht, wo jedes Stück außer dem ersten beginnt
        let (count, wide) = (self.size.div_ceil(self.chunk), if self.size > u64::from(u32::MAX) { 8 } else { 4 });
        let table = (count - 1) * wide;
        let offset = |i: u64| -> io::Result<u64> {
            let mut b = [0; 8];
            match i {
                0 => return Ok(0),
                _ if i == count => return self.s.size.checked_sub(table).ok_or_else(bad),
                _ => self.vol.read(&self.s, (i - 1) * wide, &mut b[..wide as usize])?,
            };
            Ok(u64::from_le_bytes(b))
        };
        let (from, to) = (offset(i)?, offset(i + 1)?);
        let size = self.chunk.min(self.size - i * self.chunk) as usize;
        let len = to.checked_sub(from).filter(|n| *n > 0 && *n <= size as u64).ok_or_else(bad)?;
        let mut b = vec![0; len as usize];
        if self.vol.read(&self.s, table + from, &mut b)? != b.len() {
            return Err(bad());
        }
        match () {
            () if b.len() == size => Some(b),
            () if self.lzx => wof::lzx(&b, size),
            () => wof::xpress(&b, size),
        }
        .ok_or_else(bad)
    }
}

impl Read for Packed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.held.position() == self.held.get_ref().len() as u64 && self.at * self.chunk < self.size {
            self.held = Cursor::new(self.part(self.at)?);
            self.at += 1;
        }
        self.held.read(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extras() {
        let first = [&[16, 0, 0, 0, 0, 2, 3, 0][..], b"AB\0xyz", &[0; 2]].concat();
        let last = |next: u8| [&[next, 0, 0, 0, 0, 1, 1, 0][..], b"C\0v"].concat();
        assert_eq!(extra([&first[..], &last(12), &[0]].concat()).unwrap(), [&first[..], &last(0)].concat());
        assert!(extra(vec![]).is_none() && extra(vec![9; 7]).is_none());
    }

    #[test]
    fn rights() {
        // Zugriffsliste vor Besitzer und Gruppe
        let sid = |n: u8| [1, 1, 0, 0, 0, 0, 0, 5, n, 0, 0, 0];
        let head = |o: u8, g: u8, d: u8| [&[1, 0, 4, 0x80, o, 0, 0, 0, g, 0, 0, 0, 0, 0, 0, 0, d, 0, 0, 0][..]].concat();
        let list = [2, 0, 8, 0, 0, 0, 0, 0];
        let disk = [&head(28, 40, 20)[..], &list, &sid(1), &sid(2)].concat();
        assert_eq!(ordered(&disk).unwrap(), [&head(20, 32, 44)[..], &sid(1), &sid(2), &list].concat());
        assert!(ordered(&disk[..30]).is_none());
    }

    #[test]
    fn streams() {
        assert_eq!(head(4, 0, 14, ":a"), [&[4, 0, 0, 0, 0, 0, 0, 0, 14, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0][..], b":\0a\0"].concat());
        let mut b = vec![];
        assert!(Exact { r: &b"abc"[..], left: 4 }.read_to_end(&mut b).is_err());
    }
}
