//! Dateien aus Windows-Sicherungen. Der Agent liest sie mit `BackupRead`, das
//! Rechte, Inhalt und weitere Ströme hintereinander liefert.

use anyhow::{Result, ensure};
use std::io::{self, ErrorKind, Read, Write};

const DATA: u32 = 1;
const SPARSE_BLOCK: u32 = 9;
/// Der Inhalt folgt in Stücken mit Lücken dazwischen.
const SPARSE: u32 = 8;

struct Head {
    id: u32,
    attributes: u32,
    size: u64,
}

/// Der nächste Strom, `None` am Ende.
fn next(r: &mut impl Read) -> Result<Option<Head>> {
    let mut b = [0; 20];
    if r.read(&mut b[..1])? == 0 {
        return Ok(None);
    }
    r.read_exact(&mut b[1..])?;
    let int = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    skip(r, int(16).into())?;
    Ok(Some(Head { id: int(0), attributes: int(4), size: u64::from(int(8)) | (u64::from(int(12)) << 32) }))
}

fn copy(r: &mut impl Read, w: &mut impl Write, n: u64) -> io::Result<()> {
    if io::copy(&mut r.take(n), w)? < n { Err(ErrorKind::UnexpectedEof.into()) } else { Ok(()) }
}

fn skip(r: &mut impl Read, n: u64) -> io::Result<()> {
    copy(r, &mut io::sink(), n)
}

/// Größe des Inhalts, wenn sie schon am Anfang feststeht.
pub fn size(r: &mut impl Read) -> Result<Option<u64>> {
    while let Some(h) = next(r)? {
        match h.id {
            DATA => return Ok((h.attributes & SPARSE == 0).then_some(h.size)),
            SPARSE_BLOCK => return Ok(None),
            _ => skip(r, h.size)?,
        }
    }
    Ok(Some(0))
}

/// Schreibt nur den Inhalt der Datei. Lücken werden zu Nullen, auch die am
/// Ende: `total` ist die Größe der Datei.
pub fn extract(r: &mut impl Read, w: &mut impl Write, total: u64) -> Result<()> {
    let (mut at, mut holes) = (0, false);
    while let Some(h) = next(r)? {
        match h.id {
            DATA => {
                copy(r, w, h.size)?;
                at += h.size;
                holes |= h.attributes & SPARSE != 0;
            }
            SPARSE_BLOCK => {
                let mut b = [0; 8];
                r.read_exact(&mut b)?;
                let (from, n) = (u64::from_le_bytes(b), h.size.saturating_sub(8));
                ensure!(from >= at && from <= total, "Lücke in der Datei beschädigt");
                copy(&mut io::repeat(0), w, from - at)?;
                copy(r, w, n)?;
                (at, holes) = (from + n, true);
            }
            _ => skip(r, h.size)?,
        }
    }
    if holes {
        copy(&mut io::repeat(0), w, total.saturating_sub(at))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(id: u32, attributes: u32, name: &str, data: &[u8]) -> Vec<u8> {
        let head = [id, attributes, data.len() as u32, 0, name.len() as u32].map(u32::to_le_bytes).concat();
        [&head, name.as_bytes(), data].concat()
    }

    #[test]
    fn content_only() {
        let b = [stream(3, 2, "", b"Rechte"), stream(DATA, 0, "", b"Inhalt"), stream(4, 0, ":zone:$DATA", b"weg")].concat();
        let mut out = vec![];
        extract(&mut &b[..], &mut out, 6).unwrap();
        assert_eq!((&out[..], size(&mut &b[..]).unwrap()), (&b"Inhalt"[..], Some(6)));
        assert!(extract(&mut &b[..40], &mut out, 6).is_err());
    }

    #[test]
    fn holes_become_zeros() {
        let block = |at: u64, d: &[u8]| stream(SPARSE_BLOCK, SPARSE, "", &[&at.to_le_bytes()[..], d].concat());
        let b = [stream(DATA, SPARSE, "", b""), block(2, b"ab"), block(6, b"c")].concat();
        let mut out = vec![];
        extract(&mut &b[..], &mut out, 9).unwrap();
        assert_eq!((&out[..], size(&mut &b[..]).unwrap()), (&b"\0\0ab\0\0c\0\0"[..], None));
    }
}
