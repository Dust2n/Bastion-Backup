//! Beschreibt den Rechner für Sicherungen und Nachweise.

use crate::system::uefi;
use bastion_core::model::{Id, zero};
use serde::Serialize;

#[derive(Serialize, Default, Clone, Debug, PartialEq)]
pub struct Hardware {
    #[serde(skip_serializing_if = "zero")]
    pub manufacturer: String,
    #[serde(skip_serializing_if = "zero")]
    pub model: String,
    #[serde(skip_serializing_if = "zero")]
    pub serial: String,
    #[serde(skip_serializing_if = "zero")]
    pub uuid: String,
    #[serde(skip_serializing_if = "zero")]
    pub bios: String,
    #[serde(skip_serializing_if = "zero")]
    pub firmware: String,
    /// Hypervisor einer VM, leer bei einem echten Rechner.
    #[serde(rename = "virtual", skip_serializing_if = "zero")]
    pub hypervisor: String,
    #[serde(skip_serializing_if = "zero")]
    pub laptop: bool,
    #[serde(skip_serializing_if = "zero")]
    pub cpu: String,
    #[serde(skip_serializing_if = "zero")]
    pub threads: usize,
    #[serde(skip_serializing_if = "zero")]
    pub memory: i64,
    #[serde(skip_serializing_if = "zero")]
    pub disks: Vec<HardwareDisk>,
}

#[derive(Serialize, Default, Clone, Debug, PartialEq)]
pub struct HardwareDisk {
    #[serde(skip_serializing_if = "zero")]
    pub name: String,
    #[serde(skip_serializing_if = "zero")]
    pub model: String,
    #[serde(skip_serializing_if = "zero")]
    pub serial: String,
    #[serde(skip_serializing_if = "zero")]
    pub size: i64,
}

fn words(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Entfernt Platzhalter, die Hersteller stehen lassen.
fn clean(s: &str) -> String {
    const FILLER: [&str; 13] = [
        "to be filled by o.e.m.",
        "default string",
        "system serial number",
        "system product name",
        "system manufacturer",
        "not specified",
        "not applicable",
        "none",
        "0",
        "00000000-0000-0000-0000-000000000000",
        "ffffffff-ffff-ffff-ffff-ffffffffffff",
        "o.e.m.",
        "oem",
    ];
    let s = words(s);
    if FILLER.contains(&&*s.to_lowercase()) { String::new() } else { s }
}

fn hypervisor(manufacturer: &str, model: &str) -> &'static str {
    let (m, p) = (manufacturer.to_lowercase(), model.to_lowercase());
    match () {
        () if m.contains("microsoft") && p.contains("virtual") => "Hyper-V",
        () if m.contains("vmware") || p.contains("vmware") => "VMware",
        () if m.contains("qemu") || p.contains("kvm") || p.contains("standard pc (") => "KVM/QEMU",
        () if m.contains("innotek") || p.contains("virtualbox") => "VirtualBox",
        () if m.contains("xen") => "Xen",
        () if m.contains("parallels") => "Parallels",
        () => "",
    }
}

/// Bauformen, die man mitnimmt, nach der Tabelle „Chassis Types“ von SMBIOS.
fn portable(chassis: u8) -> bool {
    matches!(chassis & 0x7f, 8..=11 | 14 | 30..=32)
}

/// Angaben aus dem BIOS.
#[derive(Default, Debug, PartialEq)]
struct Bios {
    manufacturer: String,
    model: String,
    serial: String,
    uuid: String,
    version: String,
    chassis: u8,
}

/// Liest die Tabelle des BIOS. `version` ist ihr Format.
#[cfg(any(windows, test))]
fn smbios(mut t: &[u8], version: (u8, u8)) -> Bios {
    let mut out = Bios::default();
    while t.len() >= 4 {
        let (kind, n) = (t[0], t[1] as usize);
        if n < 4 || n > t.len() {
            break;
        }
        // Hinter den Feldern stehen die Texte, am Ende zwei Nullen
        let end = t[n..].windows(2).position(|w| w == [0, 0]).map_or(t.len(), |i| n + i);
        let texts: Vec<_> = t[n..end].split(|b| *b == 0).collect();
        let text = |at: usize| {
            let i = t[..n].get(at).copied().unwrap_or(0) as usize;
            i.checked_sub(1).and_then(|i| texts.get(i)).map(|s| String::from_utf8_lossy(s).trim().to_owned()).unwrap_or_default()
        };
        match kind {
            0 => out.version = words(&[text(4), text(5), text(8)].join(" ")),
            1 => {
                (out.manufacturer, out.model, out.serial) = (text(4), text(5), text(7));
                if let Some(u) = t[..n].get(8..24) {
                    out.uuid = bastion_core::guid(u, version >= (2, 6)).to_uppercase();
                }
            }
            3 if out.chassis == 0 => out.chassis = t[..n].get(5).copied().unwrap_or(0),
            127 => break,
            _ => {}
        }
        t = &t[(end + 2).min(t.len())..];
    }
    out
}

/// Fehlende Angaben bleiben leer, ein Fehler hält keine Sicherung auf.
pub fn collect() -> Hardware {
    let (b, mut h) = os::collect();
    (h.manufacturer, h.model, h.serial, h.uuid) = (clean(&b.manufacturer), clean(&b.model), clean(&b.serial), clean(&b.uuid));
    h.bios = words(&b.version);
    h.firmware = if uefi() { "uefi" } else { "bios" }.into();
    h.hypervisor = hypervisor(&h.manufacturer, &h.model).into();
    h.laptop = portable(b.chassis) && h.hypervisor.is_empty();
    os::finish(&mut h);
    h
}

pub use os::environment;

#[cfg(unix)]
mod os {
    use super::{Bios, Hardware, clean, words};
    use crate::system::os_version;
    use std::fs;

    fn read(p: &str) -> String {
        String::from_utf8_lossy(&fs::read(p).unwrap_or_default()).trim().to_owned()
    }

    fn dmi(k: &str) -> String {
        read(&format!("/sys/class/dmi/id/{k}"))
    }

    pub fn collect() -> (Bios, Hardware) {
        let bios = Bios {
            manufacturer: dmi("sys_vendor"),
            model: dmi("product_name"),
            serial: dmi("product_serial"),
            uuid: dmi("product_uuid").to_uppercase(),
            version: [dmi("bios_vendor"), dmi("bios_version"), dmi("bios_date")].join(" "),
            chassis: dmi("chassis_type").parse().unwrap_or(0),
        };
        let mut h = Hardware::default();
        for (k, v) in read("/proc/cpuinfo").lines().filter_map(|l| l.split_once(':')) {
            match k.trim() {
                "model name" | "Model" | "Hardware" if h.cpu.is_empty() => h.cpu = words(v),
                "processor" => h.threads += 1,
                _ => {}
            }
        }
        let mem = read("/proc/meminfo");
        let kib = mem.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<i64>().ok());
        h.memory = kib.unwrap_or(0) << 10;
        (bios, h)
    }

    pub fn finish(h: &mut Hardware) {
        let version = clean(&dmi("product_version"));
        if !h.model.is_empty() && !version.is_empty() && !h.model.contains(&version) && h.hypervisor.is_empty() {
            h.model += &format!(" {version}");
        }
    }

    /// Betriebssystem und Kernel.
    pub fn environment() -> String {
        match read("/proc/sys/kernel/osrelease") {
            k if k.is_empty() => os_version(),
            k => format!("{} · Kernel {k}", os_version()),
        }
    }
}

#[cfg(windows)]
mod os {
    use super::{Bios, Hardware, smbios, words};
    use crate::system::os_version;
    use bastion_windows::{registry, system};

    pub fn collect() -> (Bios, Hardware) {
        let mut bios = system::smbios().map(|b| smbios(&b[8..], (b[1], b[2]))).unwrap_or_default();
        if let Some(k) = registry::machine("HARDWARE\\DESCRIPTION\\System\\BIOS").ok().filter(|_| bios.model.is_empty()) {
            bios.manufacturer = k.text("SystemManufacturer").unwrap_or_default();
            bios.model = k.text("SystemProductName").unwrap_or_default();
        }
        let cpu = registry::machine("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0").ok().and_then(|k| k.text("ProcessorNameString"));
        let h = Hardware {
            cpu: words(&cpu.unwrap_or_default()),
            threads: std::thread::available_parallelism().map_or(0, usize::from),
            memory: system::memory() as i64,
            ..Hardware::default()
        };
        (bios, h)
    }

    pub fn finish(_: &mut Hardware) {}

    /// Betriebssystem, im Rettungssystem „Windows PE“ mit seiner Version.
    pub fn environment() -> String {
        if registry::machine("SYSTEM\\CurrentControlSet\\Control\\MiniNT").is_err() {
            return os_version();
        }
        let k = registry::machine("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion").ok();
        let build = k.as_ref().and_then(|k| k.text("CurrentBuild")).unwrap_or_default();
        let ubr = k.and_then(|k| k.number("UBR")).map(|n| format!(".{n}")).unwrap_or_default();
        format!("Windows PE {build}{ubr}")
    }
}

/// Erkennt den Rechner wieder. Leer, wenn er keine Kennung hat.
pub fn machine_id(h: &Hardware) -> String {
    if h.uuid.is_empty() && h.serial.is_empty() {
        return String::new();
    }
    let all = [&*h.uuid, &h.serial, &h.manufacturer, &h.model].join("|").to_lowercase();
    Id::of(all.as_bytes()).to_string()[..16].into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn structure(kind: u8, fields: &[u8], texts: &[&str]) -> Vec<u8> {
        let mut b = [&[kind, 4 + fields.len() as u8, 0, 0], fields].concat();
        for t in texts {
            b.extend(t.as_bytes());
            b.push(0);
        }
        if texts.is_empty() {
            b.push(0);
        }
        b.push(0);
        b
    }

    #[test]
    fn bios_table() {
        let id: Vec<u8> = (0..16).map(|i| i * 0x11).collect();
        let system = structure(1, &[&[1, 2, 0, 3], &id[..]].concat(), &["Firma", "Modell 1", "ABC123"]);
        let all = [
            structure(0, &[1, 2, 0, 0, 3], &["Firma", "1.18.0", "03/12/2025"]),
            system,
            structure(3, &[1, 0x8a], &["Firma"]),
            structure(127, &[], &[]),
        ]
        .concat();
        let b = smbios(&all, (3, 4));
        assert_eq!((&*b.manufacturer, &*b.model, &*b.serial), ("Firma", "Modell 1", "ABC123"));
        assert_eq!((&*b.version, &*b.uuid), ("Firma 1.18.0 03/12/2025", "33221100-5544-7766-8899-AABBCCDDEEFF"));
        assert!(portable(b.chassis) && !portable(3) && !portable(35));
        assert_eq!(smbios(&all, (2, 4)).uuid, "00112233-4455-6677-8899-AABBCCDDEEFF");
        for broken in [&[][..], &[1], &[1, 2, 0, 0], &[1, 200, 0, 0, 5], &structure(1, &[9; 4], &[])] {
            smbios(broken, (3, 0));
        }
    }

    #[test]
    fn names() {
        assert_eq!(clean(" To Be  Filled By O.E.M. "), "");
        assert_eq!(hypervisor("QEMU", "Standard PC (Q35 + ICH9, 2009)"), "KVM/QEMU");
        assert_eq!(hypervisor("Microsoft Corporation", "Surface"), "");
        assert_eq!(machine_id(&Hardware::default()), "");
        assert_eq!(machine_id(&Hardware { uuid: "A".into(), ..Hardware::default() }).len(), 16);
    }
}
