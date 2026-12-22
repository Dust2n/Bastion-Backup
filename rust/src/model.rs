//! Beschreibung einer Sicherung, als JSON gleich mit `internal/repo`.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::{collections::BTreeMap, fmt};

/// SHA-256 des unverschlüsselten Inhalts.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Id(pub [u8; 32]);

impl Id {
    pub fn of(b: &[u8]) -> Self {
        let d = ring::digest::digest(&ring::digest::SHA256, b);
        Self(d.as_ref().try_into().expect("SHA-256 hat 32 Byte"))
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
        let s = std::borrow::Cow::<str>::deserialize(d)?;
        let mut id = [0; 32];
        if s.len() != 64 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(D::Error::custom("ungültige Blocknummer"));
        }
        for (i, b) in id.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(D::Error::custom)?;
        }
        Ok(Self(id))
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
fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

fn zero<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Info {
    pub snapshot_id: String,
    pub hostname: String,
    pub os: String,
    pub kind: String,
    pub time: String,
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub zones: Vec<Zone>,
}

#[derive(Serialize, Deserialize, PartialEq)]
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
    #[serde(deserialize_with = "nullable")]
    pub volumes: Vec<Volume>,
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub warnings: Vec<String>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Volume {
    pub key: String,
    pub root: String,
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
#[derive(Serialize, Deserialize, Default)]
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
    #[serde(rename = "u", skip_serializing_if = "zero")]
    pub uid: u32,
    #[serde(rename = "g", skip_serializing_if = "zero")]
    pub gid: u32,
    #[serde(rename = "r", skip_serializing_if = "zero")]
    pub rdev: u64,
    #[serde(rename = "l", skip_serializing_if = "zero")]
    pub link: String,
    #[serde(rename = "fid", skip_serializing_if = "zero")]
    pub file_id: String,
    #[serde(rename = "x", skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub xattrs: BTreeMap<String, Blob>,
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
