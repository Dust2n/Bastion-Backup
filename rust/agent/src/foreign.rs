//! Beschreibt ein Windows, das gerade nicht läuft: Platten, Laufwerke und was
//! die Registrierung über den Rechner sagt.

use bastion_core::guid;
use bastion_core::human;
use bastion_core::layout::{Disk, Machine, Partition};
use bastion_core::model::nullable;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Partition, wie sie das Speichermodul von Windows nennt.
#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "PascalCase")]
pub struct PsPart {
    pub number: i64,
    pub offset: i64,
    pub size: i64,
    pub gpt_type: String,
    pub mbr_type: i64,
    pub active: bool,
    pub letter: String,
    #[serde(rename = "FS")]
    pub fs: String,
    pub label: String,
    pub free: i64,
    #[serde(rename = "VSize")]
    pub vsize: i64,
    /// Kennung der Partition (GPT), nur bei eingebundenen Platten.
    pub guid: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "PascalCase")]
pub struct PsDisk {
    pub number: i64,
    pub size: i64,
    pub style: String,
    pub model: String,
    pub serial: String,
    pub system: bool,
    /// Kennung der Platte (MBR), nur bei eingebundenen Platten.
    pub signature: u32,
    #[serde(deserialize_with = "nullable")]
    pub partitions: Vec<PsPart>,
}

pub const ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const MSR: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
const RECOVERY: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";

fn kind(p: &PsPart) -> String {
    p.gpt_type.trim_matches(['{', '}']).to_lowercase()
}

/// Aufgabe einer Partition, wenn ihre Art sie schon festlegt.
pub fn role(p: &PsPart) -> &'static str {
    match (&*kind(p), p.mbr_type) {
        (ESP, _) | (_, 0xef) => "esp",
        (MSR, _) => "msr",
        (RECOVERY, _) | (_, 0x27) => "recovery",
        _ => "",
    }
}

/// `system` ist das Laufwerk mit Windows.
pub fn machine(disks: &[PsDisk], system: &str) -> Machine {
    let partition = |d: &PsDisk, p: &PsPart| {
        let gpt = kind(p);
        let mount = if p.letter.is_empty() { String::new() } else { format!("{}:", p.letter.to_uppercase()) };
        let mbr = !d.style.eq_ignore_ascii_case("gpt");
        let fs = p.fs.to_lowercase();
        let role = match role(p) {
            r if !r.is_empty() => r,
            _ if mount.is_empty() && d.style.eq_ignore_ascii_case("mbr") && p.active => "boot", // „System-reserviert“
            _ if mount.is_empty() => "other",
            _ if mount == system => "system",
            _ => "data",
        };
        let saved = ["system", "data"].contains(&role) && ["ntfs", "refs"].contains(&&*fs);
        Partition {
            number: p.number,
            offset: p.offset,
            size: p.size,
            typ: if mbr { format!("0x{:02x}", p.mbr_type) } else { gpt.clone() },
            role: role.into(),
            fs,
            label: p.label.clone(),
            used: if p.vsize > 0 { p.vsize - p.free } else { 0 },
            active: p.active,
            volume: if saved { mount.clone() } else { String::new() },
            mount,
            ..Partition::default()
        }
    };
    let disk = |d: &PsDisk| Disk {
        number: d.number,
        path: format!("\\\\.\\PhysicalDrive{}", d.number),
        size: d.size,
        style: d.style.to_lowercase(),
        model: d.model.clone(),
        serial: d.serial.clone(),
        system: d.system,
        partitions: d.partitions.iter().map(|p| partition(d, p)).collect(),
    };
    let mut m = Machine { os: "windows".into(), disks: disks.iter().map(disk).collect(), ..Machine::default() };
    for p in m.disks.iter().flat_map(|d| &d.partitions).filter(|p| p.volume.is_empty() && !p.fs.is_empty()) {
        let what = format!("({}, {})", p.fs.to_uppercase(), human(p.size));
        match &*p.role {
            "data" => {
                m.missing.push(p.mount.clone());
                m.not_included.push(format!("{} {what}", p.mount));
            }
            "other" if ["ntfs", "refs"].contains(&&*p.fs) => m.not_included.push(format!("Volume ohne Laufwerksbuchstaben {what}")),
            _ => {}
        }
    }
    m
}

/// Was die Registrierung im Image über den Rechner sagt.
#[derive(Default)]
pub struct Origin {
    pub hostname: String,
    pub version: String,
    /// So viele Minuten liegt die Ortszeit hinter UTC.
    pub bias: Option<i32>,
    /// Die Uhr im BIOS zeigt UTC.
    pub utc: bool,
    /// Laufwerksbuchstabe → Kennung der Partition
    devices: BTreeMap<char, Vec<u8>>,
}

impl Origin {
    /// Merkt sich einen Eintrag aus `MountedDevices`, wenn er zu einem
    /// Buchstaben gehört.
    pub fn device(&mut self, name: &str, id: Vec<u8>) {
        let letter = name.strip_prefix("\\DosDevices\\").and_then(|l| l.strip_suffix(':')).and_then(|l| l.parse::<char>().ok());
        if let Some(l) = letter.filter(char::is_ascii_alphabetic) {
            self.devices.insert(l.to_ascii_uppercase(), id);
        }
    }
}

/// Name aus einer Registrierung: `Windows 11 Pro 23H2 (22631)`.
pub fn version(text: impl Fn(&str) -> String) -> String {
    let (mut name, build) = (text("ProductName"), text("CurrentBuild"));
    if build.parse::<u32>().is_ok_and(|n| n >= 22000) {
        name = name.replacen("Windows 10", "Windows 11", 1); // so nennt es Windows selbst nicht
    }
    format!("{name} {} ({build})", text("DisplayVersion")).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Ein Windows, wie es in die Sicherung kommt.
pub struct Foreign {
    pub layout: Machine,
    /// Laufwerk auf dem Rechner (`C:`) → wie es hier heißt.
    pub source: HashMap<String, String>,
    pub warnings: Vec<String>,
}

/// Gibt den Volumes ihre Buchstaben zurück. `system` heißt hier das mit
/// Windows.
pub fn describe(mut disks: Vec<PsDisk>, origin: &Origin, system: &str) -> Foreign {
    let (letters, warnings) = original_letters(&disks, &origin.devices, system);
    let mut source = HashMap::new();
    for d in &mut disks {
        for p in &mut d.partitions {
            let here = std::mem::take(&mut p.letter);
            if let Some(l) = letters.get(&here) {
                d.system |= here == system;
                p.letter = l.to_string();
                source.insert(format!("{l}:"), here);
            }
        }
    }
    let windows = letters.get(system).map(|l| format!("{l}:")).unwrap_or_default();
    let mut layout = machine(&disks, &windows);
    let uefi = layout.disks.iter().flat_map(|d| &d.partitions).any(|p| p.role == "esp");
    layout.firmware = if uefi { "uefi" } else { "bios" }.into();
    Foreign { layout, source, warnings }
}

// ---------- Laufwerksbuchstaben ----------

/// Woran Windows eine Partition wiedererkennt.
#[derive(Debug, PartialEq)]
enum Device {
    Mbr { signature: u32, offset: i64 },
    Gpt(String),
}

impl Device {
    fn parse(b: &[u8]) -> Option<Self> {
        if let Some(g) = b.strip_prefix(b"DMIO:ID:").filter(|g| g.len() == 16) {
            return Some(Self::Gpt(guid(g, true)));
        }
        let (signature, offset) = b.split_at_checked(4)?;
        Some(Self::Mbr { signature: u32::from_le_bytes(signature.try_into().ok()?), offset: i64::from_le_bytes(offset.try_into().ok()?) })
    }

    fn is(&self, d: &PsDisk, p: &PsPart) -> bool {
        match self {
            Self::Gpt(g) => *g == p.guid.trim_matches(['{', '}', ' ']).to_lowercase(),
            Self::Mbr { signature, offset } => d.signature != 0 && *signature == d.signature && *offset == p.offset,
        }
    }
}

/// Buchstaben, die die Volumes auf ihrem Rechner hatten, nach dem hiesigen.
/// Kennt die Registrierung eines nicht, bekommt es den nächsten freien. Das
/// mit Windows wird dann `C:`.
fn original_letters(disks: &[PsDisk], devices: &BTreeMap<char, Vec<u8>>, system: &str) -> (HashMap<String, char>, Vec<String>) {
    let parts: Vec<_> = disks.iter().flat_map(|d| d.partitions.iter().map(move |p| (d, p))).filter(|(_, p)| !p.letter.is_empty()).collect();
    let mut known: HashMap<String, char> = HashMap::new();
    for (l, b) in devices {
        let Some(dev) = Device::parse(b) else { continue };
        if let Some((_, p)) = parts.iter().find(|(d, p)| dev.is(d, p) && !known.contains_key(&p.letter)) {
            known.insert(p.letter.clone(), *l);
        }
    }
    let mut warnings = vec![];
    // Die Buchstaben von Platten, die hier fehlen, bleiben ihnen
    let mut taken: HashSet<char> = devices.keys().copied().collect();
    if !system.is_empty() && !known.contains_key(system) {
        if known.values().any(|l| *l == 'C') {
            warnings.push("Laufwerksbuchstaben aus dem Image widersprüchlich, neu vergeben (Windows-Volume = C:)".into());
            known.clear();
            taken.clear();
        }
        known.insert(system.into(), 'C');
        taken.insert('C');
    }
    let silent = !warnings.is_empty();
    for (_, p) in parts {
        if known.contains_key(&p.letter) {
            continue;
        }
        let Some(l) = ('D'..='Z').find(|l| !taken.contains(l)) else { break };
        known.insert(p.letter.clone(), l);
        taken.insert(l);
        if !silent {
            warnings.push(format!("Volume {:?} hatte im Image keinen Laufwerksbuchstaben, gesichert als {l}:", p.label));
        }
    }
    (known, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(letter: &str, offset: i64, guid: &str) -> PsPart {
        PsPart { letter: letter.into(), offset, guid: guid.into(), label: letter.into(), ..PsPart::default() }
    }

    fn mbr(signature: u32, offset: i64) -> Vec<u8> {
        [&signature.to_le_bytes()[..], &offset.to_le_bytes()].concat()
    }

    fn letters(disks: &[PsDisk], devices: &[(char, Vec<u8>)], system: &str) -> (Vec<(String, char)>, usize) {
        let (l, w) = original_letters(disks, &devices.iter().cloned().collect(), system);
        let mut l: Vec<_> = l.into_iter().collect();
        l.sort();
        (l, w.len())
    }

    #[test]
    fn drive_letters() {
        let id: Vec<u8> = b"DMIO:ID:".iter().copied().chain((0..16).map(|i| i * 0x11)).collect();
        assert_eq!(Device::parse(&id), Some(Device::Gpt("33221100-5544-7766-8899-aabbccddeeff".into())));
        assert_eq!(Device::parse(&[1, 2, 3]), None);
        let disks = [
            PsDisk { signature: 7, partitions: vec![part("X", 100, ""), part("Y", 200, "")], ..PsDisk::default() },
            PsDisk { partitions: vec![part("Z", 0, "{33221100-5544-7766-8899-AABBCCDDEEFF}")], ..PsDisk::default() },
        ];
        let known = [('C', mbr(7, 100)), ('E', mbr(7, 200)), ('F', id)];
        let own = |a: &[(&str, char)]| a.iter().map(|(a, b)| ((*a).to_owned(), *b)).collect::<Vec<_>>();
        assert_eq!(letters(&disks, &known, "X"), (own(&[("X", 'C'), ("Y", 'E'), ("Z", 'F')]), 0));
        // Unbekannte Volumes, D: gehört einer Platte, die fehlt
        assert_eq!(letters(&disks, &[('D', mbr(9, 1))], "X"), (own(&[("X", 'C'), ("Y", 'E'), ("Z", 'F')]), 2));
        // Ein anderes Volume will C: sein
        assert_eq!(letters(&disks, &[('C', mbr(7, 200))], "X"), (own(&[("X", 'C'), ("Y", 'D'), ("Z", 'E')]), 1));
    }
}
