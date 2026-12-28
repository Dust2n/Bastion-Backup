//! Liest Angaben und Inhalt aus dem Snapshot eines NTFS-Volumes, ohne die
//! Dateien zu öffnen. Der Inhalt ist Byte für Byte der Strom von `BackupRead`,
//! sonst gälte beim nächsten Backup alles als neu.
//!
//! Was hier nicht eindeutig zu lesen ist, liest Windows: gepackte und
//! verschlüsselte Dateien, Lücken, Dateien in der Cloud, deduplizierte und
//! solche mit eigener Kennung.

use super::mft::{DATA, Reader, Record, Stream, Volume};
use super::stream::{Exact, PACKED, PACKED_DATA, Packed, Part, extra, head, ordered, tag};
use crate::system::attribute::{DIRECTORY, NORMAL, REPARSE, SPARSE};
use bastion_windows::file::{Info, to_ns};
use std::collections::HashMap;
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::Arc;

const INFO: u32 = 0x10;
const NAME: u32 = 0x30;
const OBJECT: u32 = 0x40;
const RIGHTS: u32 = 0x50;
const LINK: u32 = 0xc0;
const EA: u32 = 0xe0;
/// Zustände, die Windows nicht als Attribut zeigt.
const HIDDEN: u32 = !0x00ff_ffff | 0x4_0000;
/// In dieser Datei stehen die Rechte aller anderen.
const SECURE: u64 = 9;

fn other() -> io::Error {
    io::Error::other("nur über Windows lesbar")
}

fn int(b: &[u8], at: usize, n: usize) -> io::Result<u64> {
    let b = b.get(at..at + n).ok_or_else(other)?;
    Ok(b.iter().rev().fold(0, |v, b| v << 8 | u64::from(*b)))
}

pub struct Raw {
    vol: Arc<Volume>,
    rights: Vec<u8>,
    /// Wo die Rechte mit dieser Nummer stehen.
    places: HashMap<u32, (usize, usize)>,
}

/// Jeder zweite Block von 256 KiB ist nur eine Kopie des vorigen.
fn places(b: &[u8]) -> HashMap<u32, (usize, usize)> {
    const BLOCK: usize = 256 << 10;
    let (mut out, mut start) = (HashMap::new(), 0);
    while start < b.len() {
        let mut at = start;
        while let (Ok(id), Ok(place), Ok(len)) = (int(b, at + 4, 4), int(b, at + 8, 8), int(b, at + 16, 4)) {
            let end = at.saturating_add(len as usize);
            if len < 40 || place != at as u64 || end > b.len().min(start + BLOCK) {
                break;
            }
            out.insert(id as u32, (at + 20, end));
            at = end.next_multiple_of(16);
        }
        start += 2 * BLOCK;
    }
    out
}

impl Raw {
    /// Nur für Snapshots: Auf einem laufenden Volume passten Tabelle und Inhalt
    /// nicht zusammen.
    pub fn of(root: &Path) -> Option<io::Result<Self>> {
        const DEVICE: &str = r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy";
        let root = root.to_str()?;
        let n = root.strip_prefix(DEVICE)?;
        let n = n.find('\\').unwrap_or(n.len());
        Some(Self::open(Path::new(&root[..DEVICE.len() + n])))
    }

    fn open(dev: &Path) -> io::Result<Self> {
        let vol = Arc::new(Volume::open(dev)?);
        let s = vol.find(SECURE, "$SDS")?.ok_or_else(other)?;
        let rights = vol.all(&s, 1 << 28)?;
        Ok(Self { vol, places: places(&rights), rights })
    }

    /// `id`: Nummer mit Zähler, wie Windows sie nennt.
    fn record(&self, id: u64) -> io::Result<Record> {
        let r = self.vol.file(id & 0xffff_ffff_ffff)?;
        if u64::from(r.sequence) == id >> 48 { Ok(r) } else { Err(other()) }
    }

    /// Eine Verknüpfung oder womit die Datei gepackt ist. Bei allem anderen,
    /// etwa OneDrive, weiß nur der zuständige Filter, was darin steht.
    fn link(&self, r: &Record) -> io::Result<Vec<u8>> {
        const OTHER_NAME: u32 = 0x2000_0000;
        let b = r.get(LINK).map_or(Ok(vec![]), |s| self.vol.all(s, 1 << 16))?;
        if b.is_empty() || tag(&b) == PACKED || tag(&b) & OTHER_NAME != 0 { Ok(b) } else { Err(other()) }
    }

    pub fn info(&self, id: u64) -> io::Result<Info> {
        let r = self.record(id)?;
        let i = r.get(INFO).and_then(Stream::here).ok_or_else(other)?;
        let time = |at| int(i, at, 8).map(|t| to_ns(t as i64));
        let mut attributes = int(i, 32, 4)? as u32 & !HIDDEN;
        if r.dir {
            attributes |= DIRECTORY;
        }
        if tag(&self.link(&r)?) == PACKED {
            attributes &= !(REPARSE | SPARSE);
        }
        // Der kurze Name zählt für Windows nicht als weiterer
        let names = r.parts.iter().filter(|(k, _, s)| *k == NAME && s.here().is_some_and(|n| n.get(65) != Some(&2)));
        Ok(Info {
            attributes: if attributes == 0 { NORMAL } else { attributes },
            size: r.get(DATA).map_or(0, |s| s.size),
            links: names.count() as u32,
            id: format!("{:08x}-{id:016x}", self.vol.serial as u32),
            created: time(0)?,
            written: time(8)?,
            changed: time(16)?,
            read: time(24)?,
        })
    }

    fn rights(&self, r: &Record) -> io::Result<Vec<u8>> {
        let b = if let Some(s) = r.get(RIGHTS) {
            self.vol.all(s, 1 << 16)?
        } else {
            let i = r.get(INFO).and_then(Stream::here).ok_or_else(other)?;
            let (from, to) = *self.places.get(&(int(i, 52, 4)? as u32)).ok_or_else(other)?;
            self.rights[from..to].to_vec()
        };
        ordered(&b).ok_or_else(other)
    }

    pub fn read(&self, id: u64) -> io::Result<Part> {
        let r = self.record(id)?;
        let link = self.link(&r)?;
        let packed = tag(&link) == PACKED;
        // Zur Kennung einer Datei gehören weitere Angaben, die woanders stehen
        if r.get(OBJECT).is_some() {
            return Err(other());
        }
        let mut out: Vec<Part> = vec![];
        let small = |out: &mut Vec<Part>, id, attributes, b: Vec<u8>| {
            out.push(Box::new(Cursor::new([head(id, attributes, b.len() as u64, ""), b].concat())));
        };
        small(&mut out, 3, 2, self.rights(&r)?);
        let ea = r.get(EA).map(|s| self.vol.all(s, 1 << 20)).transpose()?;
        let (mut data, mut named, mut inside) = (None, vec![], None);
        for (kind, name, s) in r.parts {
            match kind {
                DATA if name.is_empty() => data = Some(s),
                DATA => {
                    let name = String::from_utf16(&name.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>());
                    match name.map_err(|_| other())? {
                        n if packed && n == PACKED_DATA => inside = Some(s),
                        n => named.push((n, s)),
                    }
                }
                // Namen, Rechte und die Verzeichnisse der Ordner
                0x10..=0x50 | 0x90..=0xe0 => (),
                _ => return Err(other()),
            }
        }
        if named.iter().any(|(_, s)| s.closed || s.sparse) {
            return Err(other());
        }
        if let Some(s) = data.filter(|s| s.size > 0 && (packed || link.is_empty())) {
            let size = s.size;
            out.push(Box::new(Cursor::new(head(1, 0, size, ""))));
            out.push(match inside {
                Some(p) if !p.closed => Box::new(Exact { r: Packed::new(self.vol.clone(), p, size, &link)?, left: size }),
                None if !packed && !s.closed && !s.sparse => Box::new(Exact { r: Reader::new(self.vol.clone(), s), left: size }),
                _ => return Err(other()),
            });
        }
        if let Some(b) = ea {
            small(&mut out, 2, 0, extra(b).ok_or_else(other)?);
        }
        for (name, s) in named {
            out.push(Box::new(Cursor::new(head(4, 0, s.size, &format!(":{name}:$DATA")))));
            out.push(Box::new(Exact { left: s.size, r: Reader::new(self.vol.clone(), s) }));
        }
        if !link.is_empty() && !packed {
            small(&mut out, 8, 0, link);
        }
        let none: Part = Box::new(io::empty());
        Ok(out.into_iter().rev().fold(none, |after, p| Box::new(p.chain(after))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_of_rights() {
        const BLOCK: usize = 256 << 10;
        let mut b = vec![0; 2 * BLOCK + 72];
        let mut put = |at: usize, id: u32, len: u32| {
            b[at + 4..at + 8].copy_from_slice(&id.to_le_bytes());
            b[at + 8..at + 16].copy_from_slice(&(at as u64).to_le_bytes());
            b[at + 16..at + 20].copy_from_slice(&len.to_le_bytes());
        };
        put(0, 256, 50);
        put(64, 257, 40);
        put(BLOCK, 9, 40); // Kopie
        put(2 * BLOCK, 258, 40);
        put(2 * BLOCK + 48, 259, 40); // reicht über das Ende
        let want = [(256, (20, 50)), (257, (84, 104)), (258, (2 * BLOCK + 20, 2 * BLOCK + 40))];
        assert_eq!(places(&b), HashMap::from(want));
        assert!(places(&[]).is_empty());
    }

    #[test]
    fn only_snapshots() {
        for p in [r"C:\", r"\\?\C:\", r"\\?\GLOBALROOT\Device\HarddiskVolume3\"] {
            assert!(Raw::of(Path::new(p)).is_none(), "{p}");
        }
    }
}
