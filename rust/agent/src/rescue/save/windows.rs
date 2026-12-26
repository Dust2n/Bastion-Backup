//! Findet unter WinPE das installierte Windows und mögliche Ziele.

use super::super::os::{detail, disks_all, drives, format_target, layout_of, location, prepare};
use super::super::ui::Ui;
use super::{Blank, Folder, Offline, Place, Share};
use crate::foreign::PsDisk;
use crate::import::{foreign, has_windows};
use crate::report::Report;
use crate::say;
use crate::system::run;
use anyhow::{Context, Result, ensure};
use bastion_core::{human, model::Zone};
use bastion_windows::file;
use bastion_windows::{disk, net};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const MSR: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";

fn root(l: char) -> PathBuf {
    format!("{l}:\\").into()
}

/// Mit dem, was zu sehen war: Daran erkennt man, was fehlt.
pub fn nothing() -> String {
    let disks: Vec<_> = disks_all().into_iter().filter(|(_, usb)| !usb).map(|(d, _)| d).collect();
    if disks.is_empty() {
        return "keine Festplatte gefunden. Ihr Treiber fehlt im Rettungssystem, oder das BIOS verwaltet sie als RAID".into();
    }
    let on = |n| {
        let one = |l: char| {
            let (fs, label) = file::volume(&root(l)).unwrap_or(("nicht lesbar".into(), String::new()));
            format!("{l}: {fs} {label}").trim().to_owned()
        };
        let all: Vec<_> = drives().filter(|l| location(*l).is_ok_and(|(d, _)| d == n)).map(one).collect();
        if all.is_empty() { "keine Laufwerke".into() } else { all.join(", ") }
    };
    let list: Vec<_> = disks.iter().map(|d| format!("{} {} ({})", d.model, human(d.size), on(d.number))).collect();
    format!("kein installiertes Windows gefunden. Für Linux das Linux-Rettungssystem starten. Gefunden: {}", list.join("; "))
}

// ---------- BitLocker ----------

fn locked(l: char) -> bool {
    const LOCKED: i32 = 0x8031_0000_u32 as i32; // FVE_E_LOCKED_VOLUME
    file::volume(&root(l)).is_err_and(|e| e.raw_os_error() == Some(LOCKED))
}

/// Anfang der Kennungen, damit man den richtigen Schlüssel findet.
fn key_ids(text: &str) -> Vec<String> {
    let ids = text.split('{').skip(1).filter_map(|t| t.split_once('}')).map(|(id, _)| id);
    ids.filter(|id| id.len() == 36).map(|id| id[..8].to_owned()).collect()
}

/// Entsperrt verschlüsselte Laufwerke mit ihrem Wiederherstellungsschlüssel.
pub fn unlock(ui: &Ui, rep: &Report) -> Result<()> {
    prepare(); // seit dem Start kann eine Platte dazugekommen sein
    for l in drives().filter(|l| locked(*l)).collect::<Vec<_>>() {
        let drive = format!("{l}:");
        let info = run("manage-bde.exe", &["-protectors", "-get", &drive, "-Type", "RecoveryPassword"]);
        let info = info.context(
            "Die Festplatte ist mit BitLocker verschlüsselt, und dieses Rettungssystem kann sie nicht entsperren. Bitte neu bauen",
        )?;
        loop {
            let lines = [
                format!("Laufwerk {drive} ist mit BitLocker verschlüsselt."),
                "Den 48-stelligen Wiederherstellungsschlüssel eingeben. Esc überspringt das Laufwerk.".into(),
                format!("Kennung: {}", key_ids(&info).join(", ")),
            ];
            let Some(key) = ui.input("BitLocker", &lines, "Schlüssel:", "").filter(|k| !k.is_empty()) else { break };
            match run("manage-bde.exe", &["-unlock", &drive, "-RecoveryPassword", key.trim()]) {
                Ok(_) => {
                    say!(rep, "BitLocker-Laufwerk {drive} entsperrt");
                    break;
                }
                Err(_) => ui.message("BitLocker", &["Der Schlüssel passt nicht.".into()], true, None),
            }
        }
    }
    Ok(())
}

// ---------- System ----------

pub fn systems() -> Result<Vec<(String, String)>> {
    let name = |l: char| {
        let label = file::volume(&root(l)).map(|v| v.1).unwrap_or_default();
        (l.to_string(), if label.is_empty() { "Windows".into() } else { format!("Windows ({label})") })
    };
    Ok(drives().filter(|l| has_windows(&l.to_string())).map(name).collect())
}

/// Laufwerke dieses Rechners mit Dateisystem, wie das Speichermodul von
/// Windows sie nennt. Ein schlankes WinPE hat dieses Modul nicht.
fn machine_disks(system: &str) -> Result<(Vec<PsDisk>, Vec<String>)> {
    let mut letters: HashMap<(usize, i64), char> = HashMap::new();
    let mut lost = vec![];
    for l in drives() {
        match location(l) {
            Ok((d, p)) => _ = letters.insert((d, p.into()), l),
            Err(_) => lost.push(format!("Laufwerk {l}: liegt auf mehreren Platten und ist nicht enthalten")),
        }
    }
    let mut out = vec![];
    for d in disks_all().into_iter().filter(|(_, usb)| !usb).map(|(d, _)| d) {
        let Ok(mut p) = layout_of(d.number) else { continue };
        (p.number, p.size, p.model, p.serial) = (d.number as i64, d.size, d.model, d.serial);
        for part in &mut p.partitions {
            let Some(&l) = letters.get(&(d.number, part.number)) else { continue };
            let Ok((fs, label)) = file::volume(&root(l)) else {
                lost.push(format!("Laufwerk {l}: ist nicht lesbar und nicht enthalten"));
                continue;
            };
            // „System-reserviert“ hat nur hier einen Buchstaben
            let boot = p.style == "MBR" && part.active && l.to_string() != system && root(l).join("bootmgr").exists();
            if !boot {
                part.letter = l.into();
            }
            (part.fs, part.label) = (fs, label);
            if let Ok((total, free)) = file::space(&root(l)) {
                (part.vsize, part.free) = (total as i64, free as i64);
            }
        }
        out.push(p);
    }
    Ok((out, lost))
}

/// War Windows nur im Ruhezustand? Dann fehlt, was noch im Speicher stand.
fn hibernated(system: &Path) -> bool {
    let mut b = [0; 4];
    File::open(system.join("hiberfil.sys")).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b.eq_ignore_ascii_case(b"hibr")
}

pub fn open(system: &str) -> Result<Offline> {
    let (disks, lost) = machine_disks(system)?;
    let im = foreign(disks, system, "installierten Windows");
    let mut warnings = im.warnings;
    warnings.extend(lost);
    if hibernated(Path::new(&format!("{system}:\\"))) {
        warnings.push("Windows ist im Ruhezustand oder Schnellstart. Geöffnete Dateien können fehlen".into());
    }
    // WinPE hält die Uhr des Rechners für seine eigene Ortszeit
    let bias = im.system.bias.unwrap_or(0);
    let here = jiff::ZonedDateTime::now().offset().seconds();
    let clock = if im.system.utc { 0 } else { i64::from(bias) * 60 };
    let now = im.system.bias.map(|_| jiff::Timestamp::now().as_second() + i64::from(here) + clock);
    Ok(Offline {
        machine: im.layout,
        hostname: im.system.hostname,
        version: if im.system.version.is_empty() { "Windows".into() } else { im.system.version },
        zones: vec![Zone { from: 0, offset: -bias * 60 }],
        now,
        paths: im.source,
        warnings,
    })
}

// ---------- Ziele ----------

pub fn places(src: &Offline) -> Result<Vec<Place>> {
    let system = src.machine.disks.iter().flat_map(|d| &d.partitions).find(|p| p.role == "system").map(|p| p.volume.clone());
    let one = |l: char| {
        let here = format!("{l}:\\");
        let key = src.paths.iter().find(|(_, p)| **p == here).map(|(k, _)| k.clone());
        let (fs, label) = file::volume(&root(l)).ok()?;
        let (size, free) = file::space(&root(l)).ok()?;
        let usb = location(l).ok().and_then(|(n, _)| detail(n)).is_some_and(|(_, usb)| usb);
        let ok = key.is_none() || key != system;
        ok.then(|| Place { at: format!("{l}:"), key, label, fs, size: size as i64, free: Some(free as i64), usb })
    };
    Ok(drives().filter_map(one).filter(|p| p.size >= super::GIB).collect())
}

pub fn formattable() -> Result<Vec<Blank>> {
    let one = |(d, usb): (super::Disk, bool)| {
        let on: Vec<_> = drives().filter(|l| location(*l).is_ok_and(|(n, _)| n == d.number)).collect();
        let name = |l: &char| file::volume(&root(*l)).map_or_else(|_| "nicht lesbar".into(), |(fs, label)| format!("{label} {fs}"));
        // Eine unlesbare Aufteilung ist nicht dasselbe wie eine leere Platte
        let parts = layout_of(d.number).ok()?.partitions;
        let parts = parts.iter().filter(|p| !p.gpt_type.eq_ignore_ascii_case(MSR)).count();
        // Auch ein Windows auf einer USB-Platte kann das zu sichernde sein
        let keep =
            on.iter().any(|l| has_windows(&l.to_string()) || root(*l).join("sources\\boot.wim").exists() || name(l).starts_with("Ventoy"));
        let content = match (parts, &on[..]) {
            (0, _) => "keine Partition".into(),
            (n, []) => format!("{n} Partition(en)"),
            _ => on.iter().map(|l| format!("{l}: {}", name(l))).collect::<Vec<_>>().join(", "),
        };
        (d.size >= super::GIB && !keep && (usb || parts == 0)).then_some(Blank { disk: d, usb, content })
    };
    Ok(disks_all().into_iter().filter_map(one).collect())
}

pub fn format(b: &Blank) -> Result<Place> {
    let l = format_target(&b.disk)?;
    let (fs, label) = file::volume(&root(l))?;
    let (size, free) = file::space(&root(l))?;
    Ok(Place { at: format!("{l}:"), key: None, label, fs, size: size as i64, free: Some(free as i64), usb: b.usb })
}

pub fn release(_: &mut Offline, _: &str) -> Result<()> {
    Ok(())
}

pub fn attach(p: &Place) -> Result<Folder> {
    Ok(Folder { path: format!("{}\\", p.at).into(), hold: Box::new(()) })
}

pub fn free(p: &Path) -> Option<i64> {
    file::space(&p.join("")).ok().map(|s| s.1 as i64)
}

pub fn connect(s: &Share, user: &str, password: &str, _write: bool) -> Result<Folder> {
    let Share::Smb(server, share, dir) = s else { anyhow::bail!("nur SMB") };
    let name = format!("\\\\{server}\\{share}");
    let hold = net::connect(&name, user, password)?;
    let path = if dir.is_empty() { format!("{name}\\") } else { format!("{name}\\{}", dir.replace('/', "\\")) };
    ensure!(Path::new(&path).is_dir(), "Ordner {dir} ist nicht vorhanden");
    Ok(Folder { path: path.into(), hold: Box::new(hold) })
}

/// Danach kann man eine USB-Platte abziehen.
pub fn detach(f: Folder) -> Result<()> {
    let text = f.path.to_string_lossy();
    if let [l, ':', ..] = text.chars().collect::<Vec<_>>()[..] {
        disk::flush(l)?;
    }
    drop(f.hold);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn recovery_ids() {
        let t = "Numerisches Kennwort:\r\n  ID: {1A2B3C4D-1111-2222-3333-444455556666}\r\nTPM:\r\n ID: {x}";
        assert_eq!(super::key_ids(t), ["1A2B3C4D"]);
    }
}
