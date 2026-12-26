//! Entpackt Dateien, die Windows mit `compact /exe` oder CompactOS gepackt
//! hat: `XPRESS` mit Huffman-Code und LZX, wie es auch in WIM-Dateien steht.

/// Kürzere Codes stehen direkt in der Tabelle.
const FAST: u32 = 10;
const LONGEST: usize = 16;

/// Huffman-Code aus den Längen seiner Zeichen.
struct Codes {
    /// Länge << 12 | Zeichen
    fast: Vec<u16>,
    count: [u32; LONGEST + 1],
    sorted: Vec<u16>,
}

impl Codes {
    fn new(lengths: &[u8]) -> Option<Self> {
        let mut count = [0; LONGEST + 1];
        lengths.iter().filter(|l| **l > 0).for_each(|l| count[usize::from(*l)] += 1);
        let mut sorted: Vec<u16> = (0..lengths.len() as u16).filter(|s| lengths[usize::from(*s)] > 0).collect();
        sorted.sort_by_key(|s| lengths[usize::from(*s)]);
        let (mut fast, mut code, mut i) = (vec![0; 1 << FAST], 0u32, 0);
        for len in 1..=LONGEST as u32 {
            for _ in 0..count[len as usize] {
                if code >> len != 0 {
                    return None;
                }
                if len <= FAST {
                    let at = (code << (FAST - len)) as usize;
                    fast[at..at + (1 << (FAST - len))].fill((len as u16) << 12 | sorted[i]);
                }
                code += 1;
                i += 1;
            }
            code <<= 1;
        }
        Some(Self { fast, count, sorted })
    }

    /// `next`: die nächsten 16 Bit. Liefert Zeichen und Länge.
    fn find(&self, next: u32) -> Option<(usize, u32)> {
        let e = self.fast[(next >> (16 - FAST)) as usize];
        if e != 0 {
            return Some((usize::from(e & 0xfff), u32::from(e >> 12)));
        }
        let (mut first, mut index) = (0, 0);
        for len in 1..=LONGEST as u32 {
            let (n, code) = (self.count[len as usize], next >> (16 - len));
            if code < first + n {
                return Some((usize::from(self.sorted[(index + code - first) as usize]), len));
            }
            index += n;
            first = (first + n) << 1;
        }
        None
    }
}

/// Bits aus 16-Bit-Wörtern, die obersten zuerst. Hinter dem Ende folgen Nullen.
struct Bits<'a> {
    b: &'a [u8],
    at: usize,
    held: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, at: 0, held: 0, n: 0 }
    }

    fn word(&mut self) {
        let one = |i: usize| u64::from(self.b.get(i).copied().unwrap_or(0));
        self.held = self.held << 16 | one(self.at + 1) << 8 | one(self.at);
        self.at += 2;
        self.n += 16;
    }

    /// Hält mindestens `n` Bit bereit.
    fn need(&mut self, n: u32) {
        while self.n < n {
            self.word();
        }
    }

    fn peek(&self) -> u32 {
        (self.held >> (self.n - 16)) as u32 & 0xffff
    }

    fn get(&mut self, n: u32) -> usize {
        self.need(n);
        self.n -= n;
        (self.held >> self.n) as usize & ((1 << n) - 1)
    }

    fn code(&mut self, c: &Codes) -> Option<usize> {
        self.need(16);
        let (s, len) = c.find(self.peek())?;
        self.n -= len;
        Some(s)
    }

    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let b = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(b)
    }
}

/// Wiederholt `len` Bytes, die `back` Bytes zurückliegen.
fn repeat(out: &mut Vec<u8>, back: usize, len: usize, size: usize) -> Option<()> {
    let from = out.len().checked_sub(back).filter(|_| back > 0)?;
    if out.len() + len > size {
        return None;
    }
    for i in from..from + len {
        out.push(out[i]);
    }
    Some(())
}

/// Entpackt ein Stück zu genau `size` Bytes. `None`: beschädigt.
pub fn xpress(b: &[u8], size: usize) -> Option<Vec<u8>> {
    let (head, rest) = b.split_at_checked(256)?;
    let codes = Codes::new(&head.iter().flat_map(|b| [b & 15, b >> 4]).collect::<Vec<_>>())?;
    let (mut r, mut out) = (Bits::new(rest), Vec::with_capacity(size));
    // Zwischen den Wörtern stehen einzelne Bytes. Wo, hängt davon ab, dass
    // immer mehr als 16 Bit gelesen sind
    r.need(32);
    while out.len() < size {
        let s = r.code(&codes)?;
        r.need(16);
        if s < 256 {
            out.push(s as u8);
            continue;
        }
        let (mut len, far) = (s & 15, (s - 256) >> 4);
        if len == 15 {
            len = match r.bytes(1)?[0] {
                255 => usize::from(u16::from_le_bytes(r.bytes(2)?.try_into().ok()?)),
                n => usize::from(n) + 15,
            };
        }
        let back = (1 << far) + r.get(far as u32);
        r.need(16);
        repeat(&mut out, back, len + 3, size)?;
    }
    Some(out)
}

/// Liest Längen als Unterschied zu den vorigen.
fn lengths(r: &mut Bits, old: &mut [u8]) -> Option<()> {
    let pre: Vec<u8> = (0..20).map(|_| r.get(4) as u8).collect();
    let codes = Codes::new(&pre)?;
    let mut i = 0;
    while i < old.len() {
        let new = |old: u8, s: usize| ((17 + usize::from(old) - s) % 17) as u8;
        let s = r.code(&codes)?;
        let (n, v) = match s {
            17 => (4 + r.get(4), 0),
            18 => (20 + r.get(5), 0),
            19 => {
                let n = 4 + r.get(1);
                (n, new(old[i], r.code(&codes).filter(|s| *s < 17)?))
            }
            _ => (1, new(old[i], s)),
        };
        let end = (i + n).min(old.len());
        old[i..end].fill(v);
        i = end;
    }
    Some(())
}

/// Fenster von 32 KiB, jedes Stück für sich.
pub fn lzx(b: &[u8], size: usize) -> Option<Vec<u8>> {
    const SLOTS: usize = 30;
    let (mut r, mut out) = (Bits::new(b), Vec::with_capacity(size));
    let (mut main, mut long, mut last) = ([0; 256 + 8 * SLOTS], [0; 249], [1usize; 3]);
    while out.len() < size {
        let kind = r.get(3);
        let block = if r.get(1) == 1 { 1 << 15 } else { r.get(16) };
        let end = out.len() + block;
        if block == 0 || end > size {
            return None;
        }
        if kind == 3 {
            // Auf das nächste ganze Wort. Was schon zu viel gelesen ist, zurück
            r.at -= 2 * (r.n / 16) as usize;
            r.at += if r.n % 16 == 0 { 2 } else { 0 };
            r.n = 0;
            for l in &mut last {
                *l = u32::from_le_bytes(r.bytes(4)?.try_into().ok()?) as usize;
            }
            out.extend(r.bytes(block)?);
            r.at += block & 1;
            continue;
        }
        let aligned = match kind {
            1 => None,
            2 => Some(Codes::new(&(0..8).map(|_| r.get(3) as u8).collect::<Vec<_>>())?),
            _ => return None,
        };
        lengths(&mut r, &mut main[..256])?;
        lengths(&mut r, &mut main[256..])?;
        lengths(&mut r, &mut long)?;
        let (codes, longer) = (Codes::new(&main)?, Codes::new(&long)?);
        while out.len() < end {
            let s = r.code(&codes)?;
            if s < 256 {
                out.push(s as u8);
                continue;
            }
            let (len, slot) = ((s - 256) & 7, (s - 256) >> 3);
            let len = 2 + if len == 7 { 7 + r.code(&longer)? } else { len };
            if slot < 3 {
                last.swap(0, slot);
            } else {
                let extra = (slot as u32 / 2).saturating_sub(1);
                let base = if slot < 4 { slot } else { (2 + (slot & 1)) << extra };
                let more = match &aligned {
                    Some(a) if extra >= 3 => r.get(extra - 3) << 3 | r.code(a)?,
                    _ => r.get(extra),
                };
                last = [(base + more).checked_sub(2)?, last[0], last[1]];
            }
            repeat(&mut out, last[0], len, end)?;
        }
    }
    calls(&mut out);
    Some(out)
}

/// Sprungziele in Programmen stehen gepackt als Adresse statt als Abstand.
fn calls(b: &mut [u8]) {
    const SIZE: i32 = 12_000_000;
    let mut i = 0;
    while i + 10 < b.len() {
        if b[i] != 0xe8 {
            i += 1;
            continue;
        }
        let v = i32::from_le_bytes([b[i + 1], b[i + 2], b[i + 3], b[i + 4]]);
        let at = i as i32;
        if v >= -at && v < SIZE {
            let new = if v >= 0 { v - at } else { v + SIZE };
            b[i + 1..i + 5].copy_from_slice(&new.to_le_bytes());
        }
        i += 5;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huffman() {
        // Längen 1, 2, 12, 12 …: kurze und lange Codes
        let mut l = vec![1, 2];
        l.extend([12; 4]);
        let c = Codes::new(&l).unwrap();
        assert_eq!(
            (c.find(0x7fff), c.find(0x8000), c.find(0xc000), c.find(0xc030)),
            (Some((0, 1)), Some((1, 2)), Some((2, 12)), Some((5, 12)))
        );
        assert_eq!(c.find(0xffff), None);
        assert!(Codes::new(&[1, 1, 1]).is_none());
    }

    /// Beispiel aus MS-XCA: `abc` hundertmal.
    #[test]
    fn xpress_example() {
        let mut b = vec![0; 256];
        (b[0x30], b[0x31], b[0x80], b[0x8f]) = (0x30, 0x23, 0x02, 0x20);
        b.extend([0xa8, 0xdc, 0x00, 0x00, 0xff, 0x26, 0x01]);
        assert_eq!(xpress(&b, 300).unwrap(), b"abc".repeat(100));
        assert!(xpress(&b, 299).is_none() && xpress(&b[..200], 300).is_none());
    }

    #[test]
    fn garbage() {
        let mut x = 1u32;
        for n in 0..2000 {
            let b: Vec<u8> = (0..n % 700)
                .map(|_| {
                    x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (x >> 16) as u8
                })
                .collect();
            assert!(xpress(&b, 4096).is_none_or(|o| o.len() == 4096));
            assert!(lzx(&b, 32768).is_none_or(|o| o.len() == 32768));
        }
    }
}
