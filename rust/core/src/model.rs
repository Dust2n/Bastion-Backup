//! Beschreibung einer Sicherung, als JSON gleich mit der Go-Version 0.7.0.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, BufRead, BufReader, Cursor, Read};

/// SHA-256 des unverschlüsselten Inhalts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Id(pub [u8; 32]);

impl Id {
    pub fn of(b: &[u8]) -> Self {
        let d = ring::digest::digest(&ring::digest::SHA256, b);
        Self(d.as_ref().try_into().expect("SHA-256 hat 32 Byte"))
    }
}

impl std::str::FromStr for Id {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut id = [0; 32];
        if s.len() != 64 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("ungültige Blocknummer");
        }
        for (i, b) in id.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| "ungültige Blocknummer")?;
        }
        Ok(Self(id))
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl Serialize for Id {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut b = [0; 64];
        for (i, v) in self.0.iter().enumerate() {
            b[2 * i] = b"0123456789abcdef"[(v >> 4) as usize];
            b[2 * i + 1] = b"0123456789abcdef"[(v & 15) as usize];
        }
        s.serialize_str(std::str::from_utf8(&b).expect("nur ASCII"))
    }
}

impl<'de> Deserialize<'de> for Id {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        std::borrow::Cow::<str>::deserialize(d)?.parse().map_err(D::Error::custom)
    }
}

/// Bytes, die im JSON als Base64 stehen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob(pub Vec<u8>);

impl Serialize for Blob {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::{display::Base64Display, engine::general_purpose::STANDARD};
        s.collect_str(&Base64Display::new(&self.0, &STANDARD))
    }
}

impl<'de> Deserialize<'de> for Blob {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let s = std::borrow::Cow::<str>::deserialize(d)?;
        STANDARD.decode(s.as_bytes()).map(Blob).map_err(D::Error::custom)
    }
}

/// Go schreibt leere Listen als `null`.
pub fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

pub fn zero<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Info {
    pub snapshot_id: String,
    #[serde(skip_serializing_if = "zero")]
    pub agent_id: String,
    pub hostname: String,
    pub os: String,
    pub kind: String,
    pub time: String,
    /// Die eine VM aus der Sicherung eines Hosts.
    #[serde(skip_serializing_if = "zero")]
    pub volume: String,
    /// 0: Beim Beginn der Datei noch nicht bekannt.
    #[serde(skip_serializing_if = "zero")]
    pub bytes: i64,
    /// Damit zeigt das Rettungssystem Zeiten wie der gesicherte Rechner.
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub zones: Vec<Zone>,
}

impl Info {
    pub fn of(s: &Snapshot) -> Self {
        Self {
            snapshot_id: s.id.clone(),
            agent_id: s.agent_id.clone(),
            hostname: s.hostname.clone(),
            os: s.os.clone(),
            kind: s.kind.clone(),
            time: s.time.clone(),
            volume: String::new(),
            bytes: s.volumes.iter().map(|v| v.bytes).sum(),
            zones: zones(&jiff::ZonedDateTime::now()),
        }
    }

    /// Der Rechner oder die VM.
    pub fn name(&self) -> &str {
        if self.volume.is_empty() { &self.hostname } else { &self.volume }
    }

    /// Zeitpunkt der Sicherung in der Zeitzone des gesicherten Rechners.
    pub fn local_time(&self) -> jiff::ZonedDateTime {
        let t = self.time.parse::<jiff::Timestamp>().unwrap_or_default();
        let zone = self.zones.iter().find(|z| t.as_second() >= z.from).and_then(|z| jiff::tz::Offset::from_seconds(z.offset).ok());
        t.to_zoned_datetime(zone.map_or_else(jiff::tz::TimeZone::system, jiff::tz::TimeZone::fixed))
    }

    /// Vorschlag für den Dateinamen.
    pub fn file_name(&self) -> String {
        let name: String = self.name().chars().map(|c| if c < ' ' || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
        format!("{name}_{}.bastion", self.local_time().strftime("%Y-%m-%d_%H%M"))
    }
}

/// Wechsel der Zeitzone vor `now`, der neueste zuerst.
pub fn zones(now: &jiff::ZonedDateTime) -> Vec<Zone> {
    let tz = now.time_zone();
    let mut z: Vec<_> =
        tz.preceding(now.timestamp()).take(20).map(|t| Zone { from: t.timestamp().as_second(), offset: t.offset().seconds() }).collect();
    if z.is_empty() {
        z.push(Zone { from: 0, offset: now.offset().seconds() });
    }
    z
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Zone {
    pub from: i64,
    pub offset: i32,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Snapshot {
    pub id: String,
    pub agent_id: String,
    pub hostname: String,
    pub os: String,
    pub plan_id: i64,
    pub kind: String,
    pub time: String,
    #[serde(skip_serializing_if = "zero")]
    pub parent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "zero")]
    pub os_version: String,
    #[serde(deserialize_with = "nullable")]
    pub volumes: Vec<Volume>,
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub warnings: Vec<String>,
    /// Programm, aus dem die Sicherung übernommen wurde.
    #[serde(skip_serializing_if = "zero")]
    pub imported: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Volume {
    pub key: String,
    pub root: String,
    #[serde(skip_serializing_if = "zero")]
    pub fs: String,
    #[serde(skip_serializing_if = "zero")]
    pub label: String,
    #[serde(skip_serializing_if = "zero")]
    pub uuid: String,
    #[serde(skip_serializing_if = "zero")]
    pub size: i64,
    #[serde(skip_serializing_if = "zero")]
    pub used: i64,
    #[serde(skip_serializing_if = "zero")]
    pub snapshot: String,
    #[serde(deserialize_with = "nullable")]
    pub tree: Vec<Id>,
    pub files: i64,
    pub bytes: i64,
    pub new_bytes: i64,
    pub errors: i64,
    #[serde(skip_serializing_if = "zero")]
    pub win_stream: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    #[default]
    #[serde(rename = "f")]
    File,
    #[serde(rename = "d")]
    Dir,
    #[serde(rename = "l")]
    Symlink,
    #[serde(rename = "h")]
    Hardlink,
    #[serde(rename = "c")]
    Char,
    #[serde(rename = "b")]
    Block,
    #[serde(rename = "p")]
    Fifo,
    #[serde(rename = "s")]
    Socket,
}

/// Ein Eintrag im Verzeichnisbaum. Ein Ordner steht immer vor seinem Inhalt.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Node {
    #[serde(rename = "p")]
    pub path: String,
    #[serde(rename = "t")]
    pub kind: Kind,
    #[serde(rename = "s", skip_serializing_if = "zero")]
    pub size: i64,
    #[serde(rename = "a", skip_serializing_if = "zero")]
    pub mode: u32,
    #[serde(rename = "m", skip_serializing_if = "zero")]
    pub mtime: i64,
    #[serde(rename = "at", skip_serializing_if = "zero")]
    pub atime: i64,
    #[serde(rename = "ct", skip_serializing_if = "zero")]
    pub ctime: i64,
    /// Erstellt (Windows).
    #[serde(rename = "bt", skip_serializing_if = "zero")]
    pub btime: i64,
    #[serde(rename = "u", skip_serializing_if = "zero")]
    pub uid: u32,
    #[serde(rename = "g", skip_serializing_if = "zero")]
    pub gid: u32,
    #[serde(rename = "r", skip_serializing_if = "zero")]
    pub rdev: u64,
    #[serde(rename = "l", skip_serializing_if = "zero")]
    pub link: String,
    /// Kurzer Dateiname (Windows).
    #[serde(rename = "sn", skip_serializing_if = "zero")]
    pub short: String,
    #[serde(rename = "fid", skip_serializing_if = "zero")]
    pub file_id: String,
    #[serde(rename = "x", skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub xattrs: BTreeMap<String, Blob>,
    /// Die Datei belegt weniger Platz als ihre Länge: Bereiche aus Nullen
    /// kommen als Lücken zurück. Swap-Dateien dürfen keine haben, deshalb
    /// nur, wenn das Original welche hatte.
    #[serde(rename = "sp", skip_serializing_if = "zero")]
    pub sparse: bool,
    /// Kleine Dateien stehen direkt im Baum.
    #[serde(rename = "i", skip_serializing_if = "Option::is_none")]
    pub inline: Option<Blob>,
    #[serde(rename = "c", skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub chunks: Vec<Id>,
    #[serde(rename = "ss", skip_serializing_if = "zero")]
    pub stream_size: i64,
}

impl Node {
    /// Ordner und Name.
    pub fn split(&self) -> (&str, &str) {
        self.path.rsplit_once('/').unwrap_or(("", &self.path))
    }
}

/// Größe eines Eintrags im Baum. Ein gefälschter Eintrag ohne Ende würde
/// sonst den ganzen Speicher füllen. Reicht für Dateien bis etwa 16 TiB.
const MAX_NODE: u64 = 1 << 30;

/// Liest die Einträge eines Verzeichnisbaums (JSON-Zeilen) der Reihe nach.
pub fn read_tree(r: impl Read, mut f: impl FnMut(Node) -> Result<()>) -> Result<()> {
    let mut r = BufReader::with_capacity(1 << 20, r);
    let mut line = vec![];
    loop {
        line.clear();
        let n = r.by_ref().take(MAX_NODE).read_until(b'\n', &mut line)?;
        ensure!((n as u64) < MAX_NODE, "Eintrag im Verzeichnisbaum ist zu groß");
        if n == 0 {
            return Ok(());
        }
        f(serde_json::from_slice(&line).context("Verzeichnisbaum lesen")?)?;
    }
}

/// Platten von VMs liegen in Blöcken fester Größe im Backup.
pub const DISK_BLOCK: usize = 1 << 20;

impl Volume {
    /// Wie viel von jeder Platte einer VM belegt ist. Blöcke nur aus Nullen
    /// schreibt die Wiederherstellung nicht, sie brauchen keinen Platz.
    pub fn occupied(&self, get: impl FnMut(&Id) -> Result<Vec<u8>>) -> Result<BTreeMap<String, i64>> {
        let empty = Id::of(&vec![0; DISK_BLOCK]);
        let mut out = BTreeMap::new();
        read_tree(ChunkReader::new(&self.tree, get), |n| {
            if n.kind == Kind::File && n.path.starts_with("disks/") {
                let full = n.chunks.iter().filter(|id| **id != empty).count() as i64;
                out.insert(n.path, full.saturating_mul(DISK_BLOCK as i64).min(n.size));
            }
            Ok(())
        })?;
        Ok(out)
    }
}

/// Liest den Inhalt einer Liste von Blöcken hintereinander.
pub struct ChunkReader<'a, F> {
    ids: std::slice::Iter<'a, Id>,
    get: F,
    cur: Cursor<Vec<u8>>,
}

impl<'a, F: FnMut(&Id) -> Result<Vec<u8>>> ChunkReader<'a, F> {
    pub fn new(ids: &'a [Id], get: F) -> Self {
        Self { ids: ids.iter(), get, cur: Cursor::default() }
    }
}

impl<F: FnMut(&Id) -> Result<Vec<u8>>> Read for ChunkReader<'_, F> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.cur.read(b)?;
            if n > 0 || b.is_empty() {
                return Ok(n);
            }
            let Some(id) = self.ids.next() else { return Ok(0) };
            self.cur = Cursor::new((self.get)(id).map_err(io::Error::other)?);
        }
    }
}

impl Snapshot {
    /// Ruft `f` für jeden Block auf, den die Sicherung braucht.
    pub fn refs(&self, get: impl Fn(&Id) -> Result<Vec<u8>>, mut f: impl FnMut(Id)) -> Result<()> {
        for v in &self.volumes {
            v.tree.iter().for_each(|id| f(*id));
            read_tree(ChunkReader::new(&v.tree, &get), |n| {
                n.chunks.into_iter().for_each(&mut f);
                Ok(())
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_used_blocks() {
        let (empty, full) = (Id::of(&vec![0; DISK_BLOCK]), Id::of(b"x"));
        let node = |path: &str, size: usize, chunks: Vec<Id>| {
            let mut b = serde_json::to_vec(&Node { path: path.into(), size: size as i64, chunks, ..Node::default() }).unwrap();
            b.push(b'\n');
            b
        };
        let tree = [
            node("vm.json", 1, vec![full]),
            node("disks/a", 4 * DISK_BLOCK, vec![empty, full, full, empty]),
            node("disks/b", DISK_BLOCK / 2, vec![full]),
            node("disks/c", DISK_BLOCK, vec![empty]),
        ]
        .concat();
        let v = Volume { tree: vec![Id::of(&tree)], ..Volume::default() };
        let got = v.occupied(|_| Ok(tree.clone())).unwrap();
        let want = [("disks/a", 2 * DISK_BLOCK), ("disks/b", DISK_BLOCK / 2), ("disks/c", 0)].map(|(p, n)| (p.to_owned(), n as i64));
        assert_eq!(got, want.into());
    }

    #[test]
    fn export_file_name() {
        let mut i = Info { hostname: "pc".into(), time: "2026-12-22T21:15:00Z".into(), ..Info::default() };
        assert!(i.file_name().starts_with("pc_2026-12-2") && i.file_name().ends_with("15.bastion"));
        i.volume = "Büro: a/b".into();
        assert!(i.file_name().starts_with("Büro_ a_b_"));
    }
}
