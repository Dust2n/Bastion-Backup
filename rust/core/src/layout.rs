//! Platten und Partitionen eines Rechners.

use crate::human;
use crate::model::{Snapshot, nullable, zero};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const MIB: i64 = 1 << 20;
const GIB: i64 = 1 << 30;

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Machine {
    pub os: String,
    pub firmware: String,
    #[serde(deserialize_with = "nullable")]
    pub disks: Vec<Disk>,
    /// Speicher, den ein Image nie enthält (LVM-Thin, ZFS), für das Protokoll.
    #[serde(skip)]
    pub not_included: Vec<String>,
    /// Eingehängte Laufwerke, die nicht im Image sind. Ein wiederhergestelltes
    /// System muss ohne sie starten.
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub missing: Vec<String>,
}

/// Bringt `/data/` und `f:\` in eine vergleichbare Form.
fn norm_volume(os: &str, key: &str) -> String {
    let key = key.trim();
    match (os, key) {
        ("windows", _) => drive(key).unwrap_or_else(|| key.to_uppercase()),
        (_, "/") => key.into(),
        _ => key.trim_end_matches('/').into(),
    }
}

/// Meint das Muster ein ganzes Windows-Laufwerk (`F:`, `F:\`, `F:\*`)?
pub fn drive(pattern: &str) -> Option<String> {
    let p = pattern.trim();
    let (letter, rest) = p.split_once(':')?;
    let ok = letter.len() == 1 && letter.as_bytes()[0].is_ascii_alphabetic() && ["", "\\", "/", "*", "\\*", "/*"].contains(&rest);
    ok.then(|| letter.to_uppercase() + ":")
}

impl Machine {
    /// Nimmt Volumes aus dem Image. Was zum Starten nötig ist, bleibt.
    /// Liefert die weggelassenen und die trotzdem gesicherten.
    pub fn skip_volumes(&mut self, keys: &[String]) -> (Vec<String>, Vec<String>) {
        let want: HashSet<_> = keys.iter().map(|k| norm_volume(&self.os, k)).filter(|k| !k.is_empty()).collect();
        let (mut skipped, mut kept) = (vec![], vec![]);
        let os = &self.os;
        let mut visit = |p: &mut Partition| {
            if p.volume.is_empty() || !want.contains(&norm_volume(os, &p.volume)) {
                return;
            }
            if p.boot_critical(os) {
                kept.push(p.volume.clone());
            } else {
                skipped.push(std::mem::take(&mut p.volume));
            }
        };
        for p in self.disks.iter_mut().flat_map(|d| &mut d.partitions) {
            visit(p);
            p.children.iter_mut().for_each(&mut visit);
        }
        (skipped, kept)
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Disk {
    pub number: i64,
    pub path: String,
    pub size: i64,
    /// `gpt` oder `mbr`
    pub style: String,
    #[serde(skip_serializing_if = "zero")]
    pub model: String,
    #[serde(skip_serializing_if = "zero")]
    pub serial: String,
    /// Von dieser Platte startet das System.
    pub system: bool,
    #[serde(deserialize_with = "nullable")]
    pub partitions: Vec<Partition>,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(default)]
pub struct Partition {
    pub number: i64,
    pub offset: i64,
    pub size: i64,
    #[serde(rename = "type", skip_serializing_if = "zero")]
    pub typ: String,
    pub role: String,
    #[serde(skip_serializing_if = "zero")]
    pub fs: String,
    #[serde(skip_serializing_if = "zero")]
    pub label: String,
    #[serde(skip_serializing_if = "zero")]
    pub uuid: String,
    #[serde(skip_serializing_if = "zero")]
    pub mount: String,
    #[serde(skip_serializing_if = "zero")]
    pub used: i64,
    #[serde(skip_serializing_if = "zero")]
    pub active: bool,
    /// Gesichertes Laufwerk in der Sicherung, leer ohne Inhalt.
    #[serde(skip_serializing_if = "zero")]
    pub volume: String,
    #[serde(skip_serializing_if = "zero")]
    pub vg: String,
    /// Logische Laufwerke bei LVM.
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub children: Vec<Partition>,
}

fn align(n: i64) -> i64 {
    n.saturating_add(MIB - 1) / MIB * MIB
}

/// Platz einer Partition auf einer neuen Platte.
enum Need {
    Nothing,
    Fixed(i64),
    /// Lässt sich verkleinern, höchstens bis zu dieser Größe.
    AtLeast(i64),
}

/// Partition auf einer neuen Platte.
#[derive(Clone)]
pub struct Planned<'a> {
    pub source: &'a Partition,
    pub size: i64,
}

/// Verteilt `usable` Bytes. Reicht der Platz, behalten alle ihre Größe und
/// das System bekommt den Rest. Sonst schrumpfen sie im gleichen Verhältnis,
/// aber nie unter das, was ihr Inhalt braucht.
fn distribute(parts: Vec<&Partition>, usable: i64) -> Result<Vec<Planned<'_>>> {
    // kleinste und gewünschte Größe, `true` bei veränderlicher
    let limits = |p: &Partition| match p.need() {
        Need::Nothing => None,
        Need::Fixed(n) => Some((align(n), align(n), false)),
        Need::AtLeast(n) => Some((n, align(p.size).max(n), true)),
    };
    let parts: Vec<_> = parts.into_iter().filter_map(|p| Some((p, limits(p)?))).collect();
    let main = parts.iter().enumerate().filter(|(_, (_, (.., scalable)))| *scalable);
    let main = main.max_by_key(|(i, (p, _))| (p.role == "system", p.size, std::cmp::Reverse(*i))).map(|(i, _)| i);
    let main = main.context("keine gesicherten Partitionen auf dem Datenträger")?;
    let (min, want) = parts.iter().fold((0, 0), |(a, b), (_, (min, want, _))| (a + min, b + want));
    ensure!(min <= usable, "Ziel zu klein: benötigt mindestens {}, verfügbar {}", human(min), human(usable));
    let share = if want <= usable { 1.0 } else { (usable - min) as f64 / (want - min) as f64 };
    let size = |(min, want, _): &(i64, i64, bool)| min + ((want - min) as f64 * share) as i64 / MIB * MIB;
    let mut plan: Vec<_> = parts.iter().map(|(p, l)| Planned { source: p, size: size(l) }).collect();
    plan[main].size += (usable - plan.iter().map(|p| p.size).sum::<i64>()) / MIB * MIB;
    Ok(plan)
}

impl Partition {
    /// Verteilt die logischen Laufwerke auf ein LVM dieser Größe. Was vorher
    /// frei war, bleibt es im gleichen Verhältnis, höchstens so viel, wie ein
    /// Snapshot braucht: ein Fünftel der Laufwerke.
    pub fn plan(&self, size: i64) -> Result<Vec<Planned<'_>>> {
        let usable = (size - 62 * MIB) / MIB * MIB;
        let before = self.size - 62 * MIB;
        let free = before - self.children.iter().map(|c| c.size).sum::<i64>();
        let want = |c: &Self| match c.need() {
            Need::Nothing => 0,
            Need::Fixed(n) => align(n),
            Need::AtLeast(n) => align(c.size).max(n),
        };
        let left = usable - self.children.iter().map(want).sum::<i64>();
        let part = if free > 0 { (usable as f64 * (free as f64 / before as f64)) as i64 } else { 0 };
        let spare = part.min(usable / 6 + 64 * MIB).min(left).max(0) / MIB * MIB;
        distribute(self.children.iter().collect(), usable - spare)
    }

    /// Ohne diese Partition startet das System nicht.
    pub fn boot_critical(&self, os: &str) -> bool {
        const MOUNTS: [&str; 6] = ["/", "/boot", "/boot/efi", "/efi", "/usr", "/var"];
        ["system", "boot", "esp"].contains(&&*self.role) || os != "windows" && MOUNTS.contains(&&*norm_volume(os, &self.mount))
    }

    fn need(&self) -> Need {
        let saved = !self.volume.is_empty();
        match &*self.role {
            "esp" => Need::Fixed(self.size.max(100 * MIB)),
            "msr" => Need::Fixed(16 * MIB),
            "biosboot" => Need::Fixed(MIB),
            "boot" if !saved => Need::Fixed(self.size),
            "swap" => Need::AtLeast(512 * MIB),
            "lvm" if self.children.iter().any(|c| !c.volume.is_empty()) => {
                let child = |c: &Self| match c.need() {
                    Need::Nothing => 0,
                    Need::Fixed(n) => align(n),
                    Need::AtLeast(n) => n + 4 * MIB,
                };
                Need::AtLeast(64 * MIB + self.children.iter().map(child).sum::<i64>())
            }
            // Den Rest legt Windows bei Bedarf selbst neu an
            "boot" | "recovery" | "system" | "data" if saved => {
                let slack = (self.used / 10).max(GIB).min(if self.role == "boot" { 256 * MIB } else { i64::MAX });
                let n = align(self.used + slack);
                // Nie mehr verlangen, als das Original hatte
                Need::AtLeast(if n > self.size && self.size > 0 { align(self.size) } else { n })
            }
            _ => Need::Nothing,
        }
    }

    pub fn all(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.children)
    }
}

impl Disk {
    /// Verteilt die Partitionen auf eine Platte dieser Größe. Vorn und hinten
    /// bleibt Platz für die Partitionstabelle.
    pub fn plan(&self, size: i64) -> Result<Vec<Planned<'_>>> {
        let mut parts: Vec<_> = self.partitions.iter().collect();
        parts.sort_by_key(|p| p.offset);
        // Eine MBR reicht nur bis 2 TiB, der Rest bleibt frei
        let (size, table) = if self.style == "gpt" { (size, 3) } else { (size.min(2 << 40), 2) };
        distribute(parts, size / MIB * MIB - table * MIB)
    }

    /// Lag ein LVM auf mehreren Platten, sind hier alle seine Laufwerke auf
    /// einer. Die neue soll sie in voller Größe aufnehmen.
    fn grow(&mut self) {
        for p in self.partitions.iter_mut().filter(|p| p.role == "lvm") {
            let want = p.children.iter().filter(|c| !matches!(c.need(), Need::Nothing)).map(|c| align(c.size)).sum::<i64>() + 64 * MIB;
            let more = want - p.size;
            if more > 0 && p.children.iter().any(|c| !c.volume.is_empty()) {
                p.size += more;
                self.size += more;
            }
        }
    }

    /// Kleinste Platte, auf die alles passt.
    pub fn required(&self) -> i64 {
        let need = |p: &Partition| match p.need() {
            Need::Nothing => 0,
            Need::Fixed(n) => align(n),
            Need::AtLeast(n) => n,
        };
        3 * MIB + self.partitions.iter().map(need).sum::<i64>()
    }

    /// Schätzt, was eine Wiederherstellung schreibt: die belegten Bereiche mit
    /// etwas Zuschlag für das Dateisystem. Nur das braucht auf einem dünn
    /// belegten Speicher Platz.
    pub fn data_size(&self) -> i64 {
        let leaf = self.partitions.iter().flat_map(|p| if p.children.is_empty() { std::slice::from_ref(p) } else { &p.children });
        let used: i64 = leaf.filter(|p| !p.volume.is_empty()).map(|p| p.used).sum();
        let n = used + used / 10 + 512 * MIB;
        if self.size > 0 { n.min(self.size) } else { n }
    }

    /// Rechnet mit dem, was in der Sicherung steckt: Von NTFS komprimierte
    /// Dateien brauchen danach mehr Platz als vorher.
    pub fn with_sizes(&self, sizes: &HashMap<&str, i64>) -> Self {
        let mut d = self.clone();
        let grow = |p: &mut Partition| {
            if let Some(n) = sizes.get(&*p.volume).filter(|_| !p.volume.is_empty()) {
                p.used = p.used.max(n + n / 50);
            }
        };
        for p in &mut d.partitions {
            grow(p);
            p.children.iter_mut().for_each(grow);
        }
        d
    }
}

pub fn machine(s: &Snapshot) -> Result<Option<Machine>> {
    s.layout.as_ref().map(|l| Machine::deserialize(l).context("Partitionslayout nicht lesbar")).transpose()
}

pub fn volume_sizes(s: &Snapshot) -> HashMap<&str, i64> {
    s.volumes.iter().map(|v| (&*v.key, v.bytes)).collect()
}

/// Leere Platten für ein System in einer neuen VM. Server, Host und
/// Rettungssystem rechnen gleich: Jede Platte hat eine andere Größe, daran
/// erkennt sie das Rettungssystem.
pub fn image_disks(s: &Snapshot) -> Result<Vec<Disk>> {
    const STEP: i64 = 4 * MIB; // LVM rundet darauf auf
    let layout = machine(s)?.filter(|_| s.kind == "image" && ["windows", "linux"].contains(&&*s.os));
    let layout = layout.context("Nur für Windows- oder Linux-Images mit gespeichertem Partitionslayout")?;
    ensure!(["uefi", "bios"].contains(&&*layout.firmware), "Firmware des Quellsystems unbekannt");
    let uefi = layout.firmware == "uefi";
    let sizes = volume_sizes(s);
    if let Some(v) = s.volumes.iter().find(|v| v.key.is_empty() || v.bytes < 0) {
        bail!("ungültiges Volume {:?}", v.key);
    }
    ensure!(sizes.len() == s.volumes.len(), "Ein Volume steht mehrfach im Backup");
    let (mut seen, mut used, mut out, mut systems) = (HashSet::new(), HashSet::new(), vec![], 0);
    for src in &layout.disks {
        let mut d = src.with_sizes(&sizes);
        d.system = false;
        d.grow();
        let (mut included, mut esp) = (false, false);
        for p in src.partitions.iter().flat_map(Partition::all) {
            let odd = [&p.fs, &p.label, &p.typ].iter().any(|t| t.contains(['\r', '\n'])) || p.volume.contains("..");
            ensure!(!odd, "ungültige Partition");
            esp |= p.role == "esp" && (s.os == "windows" || !p.volume.is_empty());
            if p.volume.is_empty() {
                continue;
            }
            ensure!(sizes.contains_key(&*p.volume) && seen.insert(&p.volume), "Volume {:?} nicht eindeutig gesichert", p.volume);
            included = true;
            if p.role == "system" {
                d.system = true;
                systems += 1;
            }
        }
        if !included {
            continue;
        }
        let gpt = d.style == "gpt";
        ensure!((gpt || d.style == "mbr") && d.size > 0 && d.size <= 64 << 40, "Datenträger {} nicht unterstützt", d.number);
        ensure!(!d.system || !uefi || esp, "EFI-Systempartition auf dem Systemdatenträger fehlt");
        ensure!(!d.system || gpt == uefi, "Firmware und Partitionstabelle nicht kompatibel");
        ensure!(
            d.partitions.iter().any(|p| matches!(p.need(), Need::AtLeast(_))),
            "keine gesicherten Partitionen auf Datenträger {}",
            d.number
        );
        d.size = (d.size.max(d.required()).max(GIB) + STEP - 1) / STEP * STEP;
        while !used.insert(d.size) {
            d.size += STEP;
        }
        let too_big = d.size > 64 << 40 || !gpt && (d.partitions.len() > 4 || d.size >= 2 << 40);
        ensure!(!too_big, "Datenträger {} zu groß oder zu viele Partitionen", d.number);
        out.push(d);
    }
    ensure!(
        systems == 1 && seen.len() == sizes.len() && out.len() <= 60,
        "genau ein Systemvolume und eindeutige Zuordnung aller Volumes auf bis zu 60 Platten erforderlich"
    );
    out.sort_by_key(|d| !d.system);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Volume;
    use serde_json::json;

    fn snap(os: &str, volumes: &[(&str, i64)], layout: serde_json::Value) -> Snapshot {
        let volumes = volumes.iter().map(|(k, n)| Volume { key: (*k).into(), bytes: *n, ..Volume::default() }).collect();
        Snapshot { kind: "image".into(), os: os.into(), volumes, layout: Some(layout), ..Snapshot::default() }
    }

    #[test]
    fn mbr_ends_at_2_tib() {
        let mut d = Disk { style: "mbr".into(), ..Disk::default() };
        d.partitions = vec![Partition { role: "system".into(), volume: "C:".into(), size: 50 * GIB, ..Partition::default() }];
        assert_eq!(d.plan(4 << 40).unwrap()[0].size, (2 << 40) - 2 * MIB);
        d.style = "gpt".into();
        assert_eq!(d.plan(4 << 40).unwrap()[0].size, (4 << 40) - 3 * MIB);
    }

    #[test]
    fn disks_of_an_image() {
        let layout = json!({"firmware": "uefi", "disks": [
            {"number": 1, "style": "gpt", "size": 80 * GIB, "partitions": [{"role": "data", "volume": "D:", "size": 79 * GIB}]},
            {"number": 0, "style": "gpt", "size": 80 * GIB, "partitions": [
                {"role": "esp", "size": 260 * MIB}, {"role": "system", "volume": "C:", "size": 79 * GIB}]}]});
        let mut s = snap("windows", &[("C:", 0), ("D:", 0)], layout.clone());
        let d = image_disks(&s).unwrap();
        assert!(d.len() == 2 && d[0].system && d[0].number == 0 && d[0].size == d[1].size + 4 * MIB, "gleiche Größe");
        s.volumes.push(Volume { key: "E:".into(), ..Volume::default() });
        assert!(image_disks(&s).is_err());
        s.volumes.pop();
        s.kind = "files".into();
        assert!(image_disks(&s).is_err());
        let mut bios = layout;
        bios["firmware"] = json!("bios");
        assert!(image_disks(&snap("windows", &[("C:", 0), ("D:", 0)], bios)).is_err());
    }

    #[test]
    fn disks_with_lvm() {
        let pv = json!({"role": "lvm", "vg": "vg", "size": 31 * GIB, "children": [{"role": "system", "volume": "/", "size": 30 * GIB}]});
        let s = snap("linux", &[("/", 0)], json!({"firmware": "bios", "disks": [{"style": "mbr", "size": 32 * GIB, "partitions": [pv]}]}));
        let d = image_disks(&s).unwrap();
        assert!(d.len() == 1 && d[0].system && d[0].size == 32 * GIB);
    }

    #[test]
    fn lvm_from_two_disks() {
        let lvs = json!([{"role": "system", "volume": "/", "size": 60 * GIB}, {"role": "data", "volume": "/srv", "size": 60 * GIB}]);
        let pv = json!({"role": "lvm", "vg": "vg", "size": 31 * GIB, "children": lvs});
        let s = snap(
            "linux",
            &[("/", 0), ("/srv", 0)],
            json!({"firmware": "bios", "disks": [{"style": "mbr", "size": 32 * GIB, "partitions": [pv]}]}),
        );
        let d = &image_disks(&s).unwrap()[0];
        let pv = &d.plan(d.size).unwrap()[0];
        assert!(d.size >= 121 * GIB && pv.source.plan(pv.size).unwrap().iter().all(|lv| lv.size >= 60 * GIB));
    }

    #[test]
    fn skipped_volumes() {
        assert_eq!(drive(" f:\\* "), Some("F:".into()));
        assert_eq!(drive("f:\\Daten"), None);
        let lv = |v: &str| Partition { role: "data".into(), mount: v.into(), volume: v.into(), ..Partition::default() };
        let pv = Partition { role: "lvm".into(), children: vec![lv("/"), lv("/var"), lv("/srv")], ..Partition::default() };
        let disks = vec![Disk { partitions: vec![pv, lv("/home")], ..Disk::default() }];
        let mut m = Machine { os: "linux".into(), disks, ..Machine::default() };
        let keys = ["/srv/", "/var", "/home", "/fehlt"].map(String::from);
        assert_eq!(m.skip_volumes(&keys), (vec!["/srv".into(), "/home".into()], vec!["/var".into()]));
        assert_eq!(m.disks[0].partitions[0].children.iter().filter(|c| !c.volume.is_empty()).count(), 2);
    }

    #[test]
    fn plans() {
        let sum = |p: &[Planned]| p.iter().map(|p| p.size).sum::<i64>();
        let d: Disk = serde_json::from_value(json!({"style": "gpt", "size": 500 * GIB, "partitions": [
            {"role": "esp", "offset": MIB, "size": 260 * MIB}, {"role": "msr", "offset": 261 * MIB, "size": 16 * MIB},
            {"role": "system", "volume": "C:", "offset": 277 * MIB, "size": 498 * GIB, "used": 80 * GIB},
            {"role": "recovery", "offset": 499 * GIB, "size": 900 * MIB}]}))
        .unwrap();
        assert!(d.plan(64 * GIB).is_err());
        assert!(d.plan(d.required()).is_ok() && d.plan(d.required() - MIB).is_err());
        for size in [128 * GIB, 1000 * GIB, 1000 * GIB + 12345] {
            let p = d.plan(size).unwrap();
            assert!(p.len() == 3 && p[0].size == 260 * MIB && p[2].size >= 88 * GIB && p.iter().all(|p| p.size % MIB == 0));
            assert_eq!(sum(&p), size / MIB * MIB - 3 * MIB);
        }
        let d: Disk = serde_json::from_value(json!({"style": "gpt", "partitions": [
            {"role": "data", "volume": "/home", "offset": 9, "size": 120 * GIB, "used": 10 * GIB},
            {"role": "system", "volume": "/", "offset": 5, "size": 100 * GIB, "used": 20 * GIB},
            {"role": "swap", "offset": 10, "size": 100 * MIB}]}))
        .unwrap();
        let p = d.plan(60 * GIB).unwrap();
        assert!(p[0].source.volume == "/" && p[0].size >= 22 * GIB && p[1].size >= 11 * GIB && p[2].size == 512 * MIB);
        assert!(p[1].size > p[0].size - 11 * GIB && sum(&p) == 60 * GIB - 3 * MIB);
        let p = d.plan(300 * GIB).unwrap();
        assert!(p[1].size == 120 * GIB && p[0].size > 170 * GIB, "der Rest gehört dem System");
        let pv: Partition = serde_json::from_value(json!({"role": "lvm", "children": [
            {"role": "system", "volume": "/", "size": 30 * GIB, "used": GIB}, {"role": "swap", "size": GIB}]}))
        .unwrap();
        assert!(matches!(pv.need(), Need::AtLeast(n) if pv.plan(n).is_ok()));
    }

    #[test]
    fn room_for_snapshots() {
        let pv = |size: i64| -> Partition {
            serde_json::from_value(json!({"role": "lvm", "size": size, "children": [
                {"role": "system", "volume": "/", "size": 11 * GIB, "used": 5 * GIB}]}))
            .unwrap()
        };
        let root = |pv: &Partition, size: i64| pv.plan(size).unwrap()[0].size;
        let half = pv(22 * GIB);
        for size in [22 * GIB, 29 * GIB, 500 * GIB] {
            let n = root(&half, size);
            assert!(n >= 11 * GIB && size - n >= n / 5 + 62 * MIB, "{size}: {n}");
        }
        // Eng: Erst kommt das Laufwerk, dann der freie Platz
        assert_eq!(root(&half, 11 * GIB + 62 * MIB), 11 * GIB);
        assert!(root(&half, 8 * GIB) < 8 * GIB);
        // Vorher war nichts frei
        assert_eq!(root(&pv(11 * GIB + 62 * MIB), 29 * GIB), 29 * GIB - 62 * MIB);
    }

    #[test]
    fn smallest_disk() {
        let d: Disk = serde_json::from_value(json!({"partitions": [
            {"role": "esp", "size": 50 * MIB}, {"role": "msr", "size": 128 * MIB}, {"role": "recovery", "size": GIB},
            {"role": "system", "volume": "C:", "size": 100 * GIB, "used": 20 * GIB}]}))
        .unwrap();
        assert_eq!(d.required(), (3 + 100 + 16) * MIB + 22 * GIB);
        // die Sicherung ist größer als der belegte Platz
        let sizes = HashMap::from([("C:", 50 * GIB)]);
        assert_eq!(d.with_sizes(&sizes).required(), 119 * MIB + align(51 * GIB + 51 * GIB / 10));
    }
}
