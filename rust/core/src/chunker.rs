//! Inhaltsabhängige Blöcke (FastCDC), bitgleich mit der Go-Version 0.7.0.

use std::io::{self, Read};

pub const MIN: usize = 256 << 10;
pub const AVG: usize = 1 << 20;
pub const MAX: usize = 4 << 20;

const MASK_S: u64 = ((1 << 22) - 1) << 40;
const MASK_L: u64 = ((1 << 18) - 1) << 44;

/// Darf sich nie ändern: Sonst passen neue Blöcke nicht mehr zu alten.
const GEAR: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut x = 0x6a09e667f3bcc908u64;
    let mut i = 0;
    while i < 256 {
        x = x.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        t[i] = z ^ (z >> 31);
        i += 1;
    }
    t
};

/// Länge des ersten Blocks in `data`.
pub fn cut(data: &[u8]) -> usize {
    let n = data.len().min(MAX);
    if n <= MIN {
        return n;
    }
    let normal = n.min(AVG);
    let mut fp = 0u64;
    for (from, to, mask) in [(MIN, normal, MASK_S), (normal, n, MASK_L)] {
        for (i, &b) in data[from..to].iter().enumerate() {
            fp = (fp << 1).wrapping_add(GEAR[b as usize]);
            if fp & mask == 0 {
                return from + i + 1;
            }
        }
    }
    n
}

/// Zerlegt einen Datenstrom. Der Puffer wird für die nächste Datei
/// weiterverwendet.
pub struct Chunker {
    buf: Vec<u8>,
    start: usize,
    end: usize,
    eof: bool,
}

impl Default for Chunker {
    fn default() -> Self {
        Self { buf: vec![0; 2 * MAX], start: 0, end: 0, eof: false }
    }
}

impl Chunker {
    /// Beginnt einen neuen Strom, von dem `head` schon gelesen ist.
    pub fn reset(&mut self, head: &[u8]) {
        self.buf[..head.len()].copy_from_slice(head);
        (self.start, self.end, self.eof) = (0, head.len(), false);
    }

    pub fn next(&mut self, r: &mut impl Read) -> io::Result<Option<&[u8]>> {
        if self.end - self.start < MAX && !self.eof {
            self.buf.copy_within(self.start..self.end, 0);
            (self.start, self.end) = (0, self.end - self.start);
            while self.end < self.buf.len() {
                match r.read(&mut self.buf[self.end..]) {
                    Ok(0) => {
                        self.eof = true;
                        break;
                    }
                    Ok(n) => self.end += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
        }
        if self.start == self.end {
            return Ok(None);
        }
        let from = self.start;
        self.start += cut(&self.buf[from..self.end]);
        Ok(Some(&self.buf[from..self.start]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize) -> Vec<u8> {
        let mut x = 1u64;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (x >> 56) as u8
            })
            .collect()
    }

    fn lens(d: &[u8]) -> Vec<usize> {
        let (mut c, mut r, mut out) = (Chunker::default(), d, vec![]);
        c.reset(&[]);
        while let Some(b) = c.next(&mut r).unwrap() {
            out.push(b.len());
        }
        out
    }

    #[test]
    fn blocks_cover_the_stream() {
        for n in [0, 1, MIN, MIN + 1, MAX, 20 << 20] {
            let l = lens(&data(n));
            assert_eq!(l.iter().sum::<usize>(), n);
            assert!(l.iter().all(|&x| x <= MAX));
            assert!(l.iter().rev().skip(1).all(|&x| x > MIN));
        }
    }

    #[test]
    fn insertion_changes_only_nearby_blocks() {
        let a = data(20 << 20);
        let mut b = a.clone();
        b.splice(100..100, *b"neu");
        let (la, lb) = (lens(&a), lens(&b));
        assert_eq!(la[1..], lb[1..]);
        assert_eq!(la[0] + 3, lb[0]);
    }
}
