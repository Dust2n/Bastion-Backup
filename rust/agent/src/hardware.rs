//! Beschreibt den Rechner für Sicherungen und Nachweise.

use crate::system::{os_version, uefi};
use bastion_core::model::{Id, zero};
use serde::Serialize;
use std::fs;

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

fn read(p: &str) -> String {
    String::from_utf8_lossy(&fs::read(p).unwrap_or_default()).trim().to_owned()
}

/// Fehlende Angaben bleiben leer, ein Fehler hält keine Sicherung auf.
pub fn collect() -> Hardware {
    let dmi = |k: &str| read(&format!("/sys/class/dmi/id/{k}"));
    let mut h = Hardware {
        manufacturer: clean(&dmi("sys_vendor")),
        model: clean(&dmi("product_name")),
        serial: clean(&dmi("product_serial")),
        uuid: clean(&dmi("product_uuid").to_uppercase()),
        bios: words(&[dmi("bios_vendor"), dmi("bios_version"), dmi("bios_date")].join(" ")),
        firmware: if uefi() { "uefi" } else { "bios" }.into(),
        ..Hardware::default()
    };
    h.hypervisor = hypervisor(&h.manufacturer, &h.model).into();
    let version = clean(&dmi("product_version"));
    if !h.model.is_empty() && !version.is_empty() && !h.model.contains(&version) && h.hypervisor.is_empty() {
        h.model += &format!(" {version}");
    }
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
    h
}

/// Betriebssystem und Kernel.
pub fn environment() -> String {
    match read("/proc/sys/kernel/osrelease") {
        k if k.is_empty() => os_version(),
        k => format!("{} · Kernel {k}", os_version()),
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

    #[test]
    fn names() {
        assert_eq!(clean(" To Be  Filled By O.E.M. "), "");
        assert_eq!(hypervisor("QEMU", "Standard PC (Q35 + ICH9, 2009)"), "KVM/QEMU");
        assert_eq!(hypervisor("Microsoft Corporation", "Surface"), "");
        assert_eq!(machine_id(&Hardware::default()), "");
        assert_eq!(machine_id(&Hardware { uuid: "A".into(), ..Hardware::default() }).len(), 16);
    }
}
