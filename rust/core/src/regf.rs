//! Registrierungsdateien von Windows ohne Windows: lesen, einzelne Werte an
//! Ort und Stelle ändern und kleine Dateien neu schreiben.

use anyhow::{Context, Result, bail, ensure};

const PAGE: usize = 4096;
const NONE: u32 = u32::MAX;
pub const TEXT: u32 = 1;
pub const BINARY: u32 = 3;
pub const NUMBER: u32 = 4;
pub const LIST: u32 = 7;
/// Tiefer verschachtelt ist nur eine beschädigte Datei.
const DEPTH: usize = 512;

/// Text, wie ihn die Registrierung speichert, mit Null am Ende.
pub fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// Text bis zur ersten Null.
pub fn text(b: &[u8]) -> String {
    let units: Vec<_> = b.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|c| *c != 0).collect();
    String::from_utf16_lossy(&units)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Value {
    pub name: String,
    pub kind: u32,
    pub data: Vec<u8>,
}

/// Ein Schlüssel mit allem darunter.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tree {
    pub name: String,
    pub values: Vec<Value>,
    pub keys: Vec<Tree>,
}

impl Tree {
    pub fn key(&mut self, name: &str) -> &mut Self {
        let i = self.keys.iter().position(|k| k.name.eq_ignore_ascii_case(name)).unwrap_or_else(|| {
            self.keys.push(Self { name: name.into(), ..Self::default() });
            self.keys.len() - 1
        });
        &mut self.keys[i]
    }

    pub fn set(&mut self, name: &str, kind: u32, data: Vec<u8>) {
        self.values.retain(|v| !v.name.eq_ignore_ascii_case(name));
        self.values.push(Value { name: name.into(), kind, data });
    }
}

pub struct Hive(Vec<u8>);

/// Ein Schlüssel als Stelle in der Datei.
#[derive(Clone, Copy)]
pub struct Key(u32);

struct Place {
    kind: u32,
    /// Wo ihre Länge steht.
    size: usize,
    /// Wo die Daten stehen. Große Werte liegen in mehreren Stücken.
    parts: Vec<(usize, usize)>,
}

fn checksum(head: &[u8]) -> u32 {
    let x = head[..508].as_chunks().0.iter().fold(0, |x, c| x ^ u32::from_le_bytes(*c));
    match x {
        0 => 1,
        NONE => NONE - 1,
        x => x,
    }
}

impl Hive {
    /// `logs`: die Protokolle daneben. Darin steht, was beim Sichern noch
    /// nicht in der Datei selbst war.
    pub fn new(b: Vec<u8>, logs: &[Vec<u8>]) -> Result<Self> {
        ensure!(b.len() > PAGE && b.starts_with(b"regf"), "keine Registrierungsdatei");
        let mut h = Self(b);
        if h.int(4)? != h.int(8)? || h.int(508)? != checksum(&h.0) {
            h.replay(logs)?;
        }
        Ok(h)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    fn slice(&self, at: usize, n: usize) -> Result<&[u8]> {
        at.checked_add(n).and_then(|end| self.0.get(at..end)).context("Registrierungsdatei beschädigt")
    }

    fn int(&self, at: usize) -> Result<u32> {
        let b = self.slice(at, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn short(&self, at: usize) -> Result<usize> {
        let b = self.slice(at, 2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]).into())
    }

    /// Holt nach, was nur in den Protokollen steht.
    fn replay(&mut self, logs: &[Vec<u8>]) -> Result<()> {
        let mut entries = vec![];
        for l in logs.iter().filter(|l| l.len() > 512 && l.starts_with(b"regf")) {
            let l = Self(l.clone());
            let mut at = 512;
            while let Ok(b"HvLE") = l.slice(at, 4) {
                let (size, number) = (l.int(at + 4)? as usize, l.int(at + 12)?);
                if size < 40 || size % 512 != 0 || l.slice(at, size).is_err() || !l.genuine(at, size)? {
                    break;
                }
                entries.push((number, l.slice(at, size)?.to_vec()));
                at += size;
            }
        }
        entries.sort_by_key(|e| e.0);
        // Bis hierher ist die Datei vollständig
        let mut next = self.int(8)?;
        entries.retain(|e| e.0 >= next);
        for (i, (number, e)) in entries.into_iter().enumerate() {
            if i > 0 && number != next {
                break;
            }
            let e = Self(e);
            let (bins, count) = (e.int(16)?, e.int(20)? as usize);
            let end = PAGE + bins as usize;
            ensure!((bins as usize).is_multiple_of(PAGE) && bins < 1 << 31, "Protokoll der Registrierung beschädigt");
            if self.0.len() < end {
                self.0.resize(end, 0);
            }
            let mut data = 40 + 8 * count;
            for i in 0..count {
                let (to, n) = (PAGE + e.int(40 + 8 * i)? as usize, e.int(44 + 8 * i)? as usize);
                let from = e.slice(data, n)?.to_vec();
                self.0.get_mut(to..to + n).context("Protokoll der Registrierung beschädigt")?.copy_from_slice(&from);
                data += n;
            }
            self.0[40..44].copy_from_slice(&bins.to_le_bytes());
            next = number.wrapping_add(1);
        }
        for at in [4, 8] {
            self.0[at..at + 4].copy_from_slice(&next.to_le_bytes());
        }
        let sum = checksum(&self.0);
        self.0[508..512].copy_from_slice(&sum.to_le_bytes());
        Ok(())
    }

    /// Stimmen die Prüfsummen dieses Eintrags?
    fn genuine(&self, at: usize, size: usize) -> Result<bool> {
        let want = |i: usize| Ok::<_, anyhow::Error>(u64::from(self.int(at + i)?) | (u64::from(self.int(at + i + 4)?) << 32));
        Ok(want(24)? == marvin(self.slice(at + 40, size - 40)?) && want(32)? == marvin(self.slice(at, 32)?))
    }

    /// Inhalt einer Zelle.
    fn cell(&self, at: u32, want: usize) -> Result<usize> {
        ensure!(at != NONE, "Registrierungsdatei beschädigt");
        let p = PAGE + at as usize;
        let size = (self.int(p)? as i32).unsigned_abs() as usize;
        ensure!(size >= want + 4, "Registrierungsdatei beschädigt");
        self.slice(p, size)?;
        Ok(p + 4)
    }

    fn node(&self, at: u32) -> Result<usize> {
        let p = self.cell(at, 76)?;
        ensure!(self.slice(p, 2)? == b"nk", "Registrierungsdatei beschädigt");
        Ok(p)
    }

    fn name(&self, at: usize, n: usize, narrow: bool) -> Result<String> {
        let b = self.slice(at, n)?;
        Ok(if narrow { b.iter().map(|b| char::from(*b)).collect() } else { text(b) })
    }

    pub fn root(&self) -> Result<Key> {
        Ok(Key(self.int(36)?))
    }

    pub fn key_name(&self, k: Key) -> Result<String> {
        let p = self.node(k.0)?;
        self.name(p + 76, self.short(p + 72)?, self.short(p + 2)? & 0x20 != 0)
    }

    pub fn keys(&self, k: Key) -> Result<Vec<Key>> {
        let p = self.node(k.0)?;
        let mut out = vec![];
        if self.int(p + 20)? > 0 {
            self.index(self.int(p + 28)?, 0, &mut out)?;
        }
        Ok(out)
    }

    fn index(&self, at: u32, depth: usize, out: &mut Vec<Key>) -> Result<()> {
        ensure!(depth < 4 && out.len() < 1 << 22, "Registrierungsdatei beschädigt");
        let p = self.cell(at, 4)?;
        let n = self.short(p + 2)?;
        let step = match self.slice(p, 2)? {
            b"lf" | b"lh" => 8,
            b"li" | b"ri" => 4,
            _ => bail!("Registrierungsdatei beschädigt"),
        };
        for i in 0..n {
            let to = self.int(p + 4 + i * step)?;
            if self.slice(p, 2)? == b"ri" { self.index(to, depth + 1, out)? } else { out.push(Key(to)) }
        }
        Ok(())
    }

    /// Öffnet `A\B\C` ab der Wurzel.
    pub fn open(&self, path: &str) -> Result<Key> {
        let mut k = self.root()?;
        for part in path.split('\\').filter(|p| !p.is_empty()) {
            let mut found = None;
            for c in self.keys(k)? {
                if self.key_name(c)?.to_lowercase() == part.to_lowercase() {
                    found = Some(c);
                    break;
                }
            }
            k = found.with_context(|| format!("{path} fehlt in der Registrierung"))?;
        }
        Ok(k)
    }

    fn places(&self, k: Key) -> Result<Vec<(String, Place)>> {
        let p = self.node(k.0)?;
        let n = self.int(p + 36)? as usize;
        let mut out = vec![];
        if n == 0 {
            return Ok(out);
        }
        let list = self.cell(self.int(p + 40)?, n.saturating_mul(4))?;
        for i in 0..n {
            let at = self.int(list + 4 * i)?;
            let v = self.cell(at, 20)?;
            ensure!(self.slice(v, 2)? == b"vk", "Registrierungsdatei beschädigt");
            let name = self.name(v + 20, self.short(v + 2)?, self.short(v + 16)? & 1 != 0)?;
            let size = self.int(v + 4)?;
            let len = (size & 0x7fff_ffff) as usize;
            let parts = match size >> 31 {
                1 => vec![(v + 8, len.min(4))],
                _ if len == 0 => vec![],
                _ => self.data(self.int(v + 8)?, len)?,
            };
            out.push((name, Place { kind: self.int(v + 12)?, size: v + 4, parts }));
        }
        Ok(out)
    }

    fn data(&self, at: u32, len: usize) -> Result<Vec<(usize, usize)>> {
        const PART: usize = 16344;
        if len <= PART || self.slice(self.cell(at, 2)?, 2)? != b"db" {
            return Ok(vec![(self.cell(at, len)?, len)]);
        }
        let p = self.cell(at, 8)?;
        let (n, list) = (self.short(p + 2)?, self.int(p + 4)?);
        let list = self.cell(list, 4 * n)?;
        let (mut left, mut out) = (len, vec![]);
        for i in 0..n {
            let part = left.min(PART);
            out.push((self.cell(self.int(list + 4 * i)?, part)?, part));
            left -= part;
        }
        ensure!(left == 0, "Registrierungsdatei beschädigt");
        Ok(out)
    }

    pub fn values(&self, k: Key) -> Result<Vec<Value>> {
        let one = |(name, p): (String, Place)| {
            let data = p.parts.iter().map(|(at, n)| self.slice(*at, *n)).collect::<Result<Vec<_>>>()?.concat();
            Ok(Value { name, kind: p.kind, data })
        };
        self.places(k)?.into_iter().map(one).collect()
    }

    pub fn value(&self, k: Key, name: &str) -> Result<Option<Value>> {
        Ok(self.values(k)?.into_iter().find(|v| v.name.eq_ignore_ascii_case(name)))
    }

    pub fn number(&self, k: Key, name: &str) -> Result<Option<u32>> {
        let v = self.value(k, name)?.filter(|v| v.kind == NUMBER && v.data.len() == 4);
        Ok(v.map(|v| u32::from_le_bytes([v.data[0], v.data[1], v.data[2], v.data[3]])))
    }

    pub fn string(&self, k: Key, name: &str) -> Result<Option<String>> {
        Ok(self.value(k, name)?.map(|v| text(&v.data)))
    }

    /// Ersetzt einen Wert durch einen gleich langen oder kürzeren. `false`:
    /// gibt es nicht oder ist zu kurz.
    pub fn replace(&mut self, k: Key, name: &str, data: &[u8]) -> Result<bool> {
        let Some((_, p)) = self.places(k)?.into_iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) else { return Ok(false) };
        let [(at, n)] = p.parts[..] else { return Ok(false) };
        // Bis 4 Bytes stehen im Eintrag selbst, längere außerhalb
        if data.len() > n || data.len() < n && data.len() <= 4 {
            return Ok(false);
        }
        self.0[at..at + data.len()].copy_from_slice(data);
        self.0[p.size..p.size + 4].copy_from_slice(&(data.len() as u32 | u32::from(n <= 4) << 31).to_le_bytes());
        Ok(true)
    }

    /// Benennt einen Wert um. Der neue Name muss gleich lang sein und aus
    /// denselben Zeichen bestehen können.
    pub fn rename(&mut self, k: Key, name: &str, new: &str) -> Result<bool> {
        ensure!(name.is_ascii() && new.is_ascii() && name.len() == new.len(), "Name passt nicht");
        let p = self.node(k.0)?;
        let n = self.int(p + 36)? as usize;
        let list = self.cell(self.int(p + 40)?, n.saturating_mul(4))?;
        for i in 0..n {
            let v = self.cell(self.int(list + 4 * i)?, 20)?;
            let (len, narrow) = (self.short(v + 2)?, self.short(v + 16)? & 1 != 0);
            if self.name(v + 20, len, narrow)?.eq_ignore_ascii_case(name) {
                let b = if narrow { new.as_bytes().to_vec() } else { new.encode_utf16().flat_map(u16::to_le_bytes).collect() };
                self.0[v + 20..v + 20 + len].copy_from_slice(&b);
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn tree(&self, k: Key) -> Result<Tree> {
        self.tree_at(k, 0)
    }

    fn tree_at(&self, k: Key, depth: usize) -> Result<Tree> {
        ensure!(depth < DEPTH, "Registrierungsdatei beschädigt");
        let keys = self.keys(k)?.into_iter().map(|c| self.tree_at(c, depth + 1)).collect::<Result<_>>()?;
        Ok(Tree { name: self.key_name(k)?, values: self.values(k)?, keys })
    }
}

/// Prüfsumme der Protokolle (Marvin32 mit festem Anfangswert).
fn marvin(b: &[u8]) -> u64 {
    const SEED: u64 = 0x82EF_4D88_7A4E_55C5;
    let (mut lo, mut hi) = (SEED as u32, (SEED >> 32) as u32);
    let mut mix = |n: u32| {
        lo = lo.wrapping_add(n);
        hi ^= lo;
        lo = lo.rotate_left(20).wrapping_add(hi);
        hi = hi.rotate_left(9) ^ lo;
        lo = lo.rotate_left(27).wrapping_add(hi);
        hi = hi.rotate_left(19);
    };
    let (all, rest) = b.as_chunks();
    let mut last = [0; 4];
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] = 0x80;
    all.iter().for_each(|c| mix(u32::from_le_bytes(*c)));
    mix(u32::from_le_bytes(last));
    mix(0);
    u64::from(lo) | (u64::from(hi) << 32)
}

// ---------- Schreiben ----------

/// Rechte aller Schlüssel einer neuen Datei: SYSTEM und Administratoren
/// dürfen alles.
const RIGHTS: [u8; 0x64] = [
    1, 0, 4, 0x80, 0x48, 0, 0, 0, 0x58, 0, 0, 0, 0, 0, 0, 0, 0x14, 0, 0, 0, // Kopf: Besitzer, Gruppe, Zugriffsliste
    2, 0, 0x34, 0, 2, 0, 0, 0, // zwei Einträge mit Vollzugriff
    0, 0, 0x18, 0, 0x3f, 0, 0xf, 0, 1, 2, 0, 0, 0, 0, 0, 5, 0x20, 0, 0, 0, 0x20, 2, 0, 0, // Administratoren
    0, 0, 0x14, 0, 0x3f, 0, 0xf, 0, 1, 1, 0, 0, 0, 0, 0, 5, 0x12, 0, 0, 0, // SYSTEM
    1, 2, 0, 0, 0, 0, 0, 5, 0x20, 0, 0, 0, 0x20, 2, 0, 0, // Besitzer: Administratoren
    1, 1, 0, 0, 0, 0, 0, 5, 0x12, 0, 0, 0, // Gruppe: SYSTEM
];

struct Writer(Vec<u8>);

impl Writer {
    fn cell(&mut self, b: &[u8]) -> u32 {
        // Jede Zelle liegt in einem Block. Der Rest wird eine freie Zelle
        let size = (b.len() + 4).next_multiple_of(8);
        let bin = (self.0.len().max(32) - 1) / PAGE * PAGE;
        if self.0.is_empty() || self.0.len() + size > bin + PAGE {
            self.close();
            let len = (size + 32).next_multiple_of(PAGE);
            let at = self.0.len() as u32;
            self.0.extend(b"hbin");
            self.0.extend([at, len as u32, 0, 0, 0, 0, 0].iter().flat_map(|n| n.to_le_bytes()));
        }
        let at = self.0.len();
        self.0.extend((-(size as i32)).to_le_bytes());
        self.0.extend(b);
        self.0.resize(at + size, 0);
        at as u32
    }

    fn close(&mut self) {
        let end = self.0.len().next_multiple_of(PAGE);
        let free = end - self.0.len();
        if free > 0 {
            self.0.extend((free as i32).to_le_bytes());
            self.0.resize(end, 0);
        }
    }

    fn value(&mut self, v: &Value) -> Result<u32> {
        ensure!(v.name.is_ascii() && v.data.len() <= 3000, "Wert {} passt nicht", v.name);
        let (size, at) = if v.data.len() <= 4 {
            let mut b = [0; 4];
            b[..v.data.len()].copy_from_slice(&v.data);
            (v.data.len() as u32 | 1 << 31, u32::from_le_bytes(b))
        } else {
            (v.data.len() as u32, self.cell(&v.data))
        };
        let mut b = [&b"vk"[..], &(v.name.len() as u16).to_le_bytes()].concat();
        b.extend([size, at, v.kind].iter().flat_map(|n| n.to_le_bytes()));
        b.extend([u16::from(!v.name.is_empty()), 0].iter().flat_map(|n| n.to_le_bytes()));
        b.extend(v.name.as_bytes());
        Ok(self.cell(&b))
    }

    fn key(&mut self, t: &Tree, parent: u32, rights: u32, root: bool) -> Result<u32> {
        ensure!(t.name.is_ascii() && t.keys.len() < 400, "Schlüssel {} passt nicht", t.name);
        let me = self.cell(&vec![0; 76 + t.name.len()]);
        let mut keys: Vec<_> = t.keys.iter().collect();
        keys.sort_by_key(|k| k.name.to_uppercase());
        let mut list = [&b"lh"[..], &(keys.len() as u16).to_le_bytes()].concat();
        for k in &keys {
            let hash = k.name.to_uppercase().bytes().fold(0_u32, |h, c| h.wrapping_mul(37).wrapping_add(c.into()));
            list.extend([self.key(k, me, rights, false)?, hash].iter().flat_map(|n| n.to_le_bytes()));
        }
        let keys_at = if keys.is_empty() { NONE } else { self.cell(&list) };
        let values = t.values.iter().map(|v| self.value(v)).collect::<Result<Vec<_>>>()?;
        let values_at = if values.is_empty() { NONE } else { self.cell(&values.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>()) };
        let longest = |i: &mut dyn Iterator<Item = usize>| i.max().unwrap_or(0) as u32;
        let flags: u16 = if root { 0x2c } else { 0x20 };
        let mut b = [&b"nk"[..], &flags.to_le_bytes(), &[0; 8]].concat();
        b.extend(
            [0, parent, keys.len() as u32, 0, keys_at, NONE, values.len() as u32, values_at, rights, NONE]
                .iter()
                .flat_map(|n: &u32| n.to_le_bytes()),
        );
        b.extend([longest(&mut keys.iter().map(|k| 2 * k.name.len())), 0].iter().flat_map(|n| n.to_le_bytes()));
        b.extend(
            [longest(&mut t.values.iter().map(|v| 2 * v.name.len())), longest(&mut t.values.iter().map(|v| v.data.len())), 0]
                .iter()
                .flat_map(|n| n.to_le_bytes()),
        );
        b.extend([t.name.len() as u16, 0].iter().flat_map(|n| n.to_le_bytes()));
        b.extend(t.name.as_bytes());
        let at = me as usize + 4;
        self.0[at..at + b.len()].copy_from_slice(&b);
        Ok(me)
    }
}

fn count(t: &Tree) -> u32 {
    1 + t.keys.iter().map(count).sum::<u32>()
}

/// Schreibt eine neue Datei, zum Beispiel die Startkonfiguration.
pub fn write(t: &Tree) -> Result<Vec<u8>> {
    let mut w = Writer(vec![]);
    let mut sk = [&b"sk\0\0"[..], &[0; 8]].concat();
    sk.extend([count(t), RIGHTS.len() as u32].iter().flat_map(|n| n.to_le_bytes()));
    sk.extend(RIGHTS);
    let rights = w.cell(&sk);
    // Es gibt nur diese eine: Sie zeigt auf sich selbst
    for i in [8, 12] {
        w.0[rights as usize + i..][..4].copy_from_slice(&rights.to_le_bytes());
    }
    let root = w.key(t, NONE, rights, true)?;
    w.close();
    let mut head = b"regf".to_vec();
    head.extend([1, 1, 0, 0, 1, 3, 0, 1, root, w.0.len() as u32, 1].iter().flat_map(|n| n.to_le_bytes()));
    head.resize(PAGE, 0);
    let sum = checksum(&head);
    head[508..512].copy_from_slice(&sum.to_le_bytes());
    head.extend(w.0);
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Tree {
        let mut t = Tree { name: "Wurzel".into(), ..Tree::default() };
        t.set("Zahl", NUMBER, 7_u32.to_le_bytes().to_vec());
        for i in 0..120 {
            let k = t.key("Viele").key(&format!("Schlüssel{i}").replace('ü', "ue"));
            k.set("Lang", BINARY, vec![i as u8; 500]);
            k.set("", TEXT, utf16("Grüße"));
        }
        t
    }

    fn sorted(mut t: Tree) -> Tree {
        t.keys = t.keys.into_iter().map(sorted).collect();
        t.keys.sort_by_key(|a| a.name.to_uppercase());
        t
    }

    #[test]
    fn round_trip() {
        let b = write(&sample()).unwrap();
        let mut h = Hive::new(b, &[]).unwrap();
        assert_eq!(h.tree(h.root().unwrap()).unwrap(), sorted(sample()));
        let k = h.open("viele\\schluessel77").unwrap();
        assert_eq!(h.string(k, "").unwrap().unwrap(), "Grüße");
        assert!(h.replace(k, "lang", &[9; 500]).unwrap() && !h.replace(k, "Lang", &[9; 501]).unwrap());
        assert!(h.rename(k, "Lang", "Kurz").unwrap());
        assert_eq!(h.value(k, "Kurz").unwrap().unwrap().data, [9; 500]);
        assert!(h.replace(k, "Kurz", &[8; 12]).unwrap() && !h.replace(k, "Kurz", &[8; 4]).unwrap());
        assert_eq!(h.value(k, "Kurz").unwrap().unwrap().data, [8; 12]);
        let root = h.root().unwrap();
        assert!(h.replace(root, "Zahl", &8_u32.to_le_bytes()).unwrap());
        assert_eq!(h.number(root, "Zahl").unwrap(), Some(8));
        assert!(h.open("Viele\\fehlt").is_err());
    }

    /// Beschädigte Dateien geben einen Fehler, keinen Absturz.
    #[test]
    fn damaged() {
        let good = write(&sample()).unwrap();
        for i in (PAGE..good.len()).step_by(97) {
            let mut b = good.clone();
            b[i] ^= 0xff;
            if let Ok(h) = Hive::new(b, &[]) {
                let _ = h.root().and_then(|r| h.tree(r));
            }
        }
        assert!(Hive::new(good[..PAGE].to_vec(), &[]).is_err());
    }

    /// Nach einem Absturz steht der letzte Stand nur im Protokoll.
    #[test]
    fn crashed() {
        let old = write(&sample()).unwrap();
        let mut new = Hive::new(old.clone(), &[]).unwrap();
        let root = new.root().unwrap();
        new.replace(root, "Zahl", &8_u32.to_le_bytes()).unwrap();
        let pages = new.bytes()[PAGE..].to_vec();
        let size = (48 + pages.len()).next_multiple_of(512);
        let ints = |n: &[u32]| n.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>();
        let mut entry = b"HvLE".to_vec();
        entry.extend(ints(&[size as u32, 0, 1, pages.len() as u32, 1]));
        let mut body = ints(&[0, pages.len() as u32]);
        body.extend(pages);
        body.resize(size - 40, 0);
        entry.extend(marvin(&body).to_le_bytes());
        entry.extend(marvin(&entry[..32]).to_le_bytes());
        entry.extend(body);
        let mut log = old[..512].to_vec();
        log.extend(&entry);
        let mut dirty = old.clone();
        dirty[4] = 2;
        let read = |logs: &[Vec<u8>]| {
            let h = Hive::new(dirty.clone(), logs).unwrap();
            assert!(h.int(4).unwrap() == h.int(8).unwrap() && h.int(508).unwrap() == checksum(&h.0));
            h.number(h.root().unwrap(), "Zahl").unwrap()
        };
        assert_eq!((read(&[]), read(&[log.clone()])), (Some(7), Some(8)));
        log[3000] ^= 1; // halb geschrieben
        assert_eq!(read(&[log]), Some(7));
    }

    /// Mit echten Dateien: BASTION_HIVES nennt den Ordner.
    #[test]
    #[ignore = "braucht Dateien eines Windows"]
    fn real() {
        let dir = std::path::PathBuf::from(std::env::var_os("BASTION_HIVES").unwrap());
        let read = |n: &str| std::fs::read(dir.join(n)).unwrap();
        for n in ["SYSTEM", "SOFTWARE"] {
            let logs = [read(&format!("{n}.LOG1")), read(&format!("{n}.LOG2"))];
            let plain = Hive(read(n));
            let h = Hive::new(read(n), &logs).unwrap();
            println!("{n}: {} / {} → {}", plain.int(4).unwrap(), plain.int(8).unwrap(), h.int(8).unwrap());
            let t = h.tree(h.root().unwrap()).unwrap();
            println!("  {} Schlüssel", count(&t));
        }
        let h = Hive::new(read("SYSTEM"), &[]).unwrap();
        let k = h.open("MountedDevices").unwrap();
        h.values(k).unwrap().iter().for_each(|v| println!("  {} {}", v.name, crate::hex(&v.data)));
        let h = Hive::new(read("BCD"), &[]).unwrap();
        let t = h.tree(h.root().unwrap()).unwrap();
        std::fs::write(dir.join("BCD.neu"), write(&t).unwrap()).unwrap();
    }
}
