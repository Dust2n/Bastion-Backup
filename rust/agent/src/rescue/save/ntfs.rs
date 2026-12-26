//! Findet im Linux-Rettungssystem ein installiertes Windows.

use super::super::super::os::winboot::{find, hive};
use super::super::super::os::{Block, tree};
use super::super::super::ui::Ui;
use super::super::Offline;
use super::{Mounts, PROBE, SOURCE};
use crate::foreign::{self, Origin, PsDisk, PsPart};
use crate::report::Report;
use crate::say;
use crate::system::{run, sys};
use anyhow::{Context, Result};
use bastion_core::model::Zone;
use bastion_core::regf::Hive;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Namen der Datenströme wie unter Windows: `datei:name`
const OPTIONS: &str = "ro,streams_interface=windows";
/// So heißen entsperrte Laufwerke.
pub const UNLOCKED: &str = "bastion-bitlk-";

// ---------- BitLocker ----------

/// Anfang der Kennungen der Wiederherstellungsschlüssel, wie sie auch in
/// Microsofts Verzeichnis stehen.
fn key_ids(dump: &str) -> Vec<String> {
    let (mut id, mut out) = ("", vec![]);
    for l in dump.lines().map(str::trim) {
        match l.split_once(':') {
            Some(("GUID", v)) => id = v.trim(),
            Some(("Protection", v)) if v.contains("recovery passphrase") && id.len() == 36 => out.push(id[..8].to_uppercase()),
            _ => {}
        }
    }
    out
}

/// Der Schlüssel soll in keiner Prozessliste stehen.
fn open_locked(dev: &str, name: &str, key: &str) -> Result<bool> {
    let args = ["open", "--type", "bitlk", "--readonly", "--key-file", "-", dev, name];
    let mut c = Command::new("cryptsetup").args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    c.stdin.take().context("cryptsetup")?.write_all(key.as_bytes())?;
    Ok(c.wait()?.success())
}

/// Entsperrt verschlüsselte Laufwerke mit ihrem Wiederherstellungsschlüssel.
pub fn unlock(ui: &Ui, rep: &Report) -> Result<()> {
    let all = tree()?;
    let locked = all.iter().flat_map(Block::all).filter(|b| b.fstype == "BitLocker" && b.children.is_empty());
    for (i, b) in locked.enumerate() {
        let name = format!("{UNLOCKED}{i}-{}", std::process::id());
        let ids = key_ids(&run("cryptsetup", &["bitlkDump", &b.path]).unwrap_or_default());
        loop {
            let lines = [
                format!("Partition {} ({}) ist mit BitLocker verschlüsselt.", b.path, bastion_core::human(b.bytes())),
                "Den 48-stelligen Wiederherstellungsschlüssel eingeben. Esc überspringt das Laufwerk.".into(),
                format!("Kennung: {}", ids.join(", ")),
            ];
            let Some(key) = ui.input("BitLocker", &lines, "Schlüssel:", "").filter(|k| !k.is_empty()) else { break };
            if open_locked(&b.path, &name, key.trim())? {
                say!(rep, "BitLocker-Laufwerk {} entsperrt", b.path);
                break;
            }
            ui.message("BitLocker", &["Der Schlüssel passt nicht.".into()], true, None);
        }
    }
    let _ = run("udevadm", &["settle"]);
    Ok(())
}

// ---------- System ----------

/// Ist auf diesem Volume ein Windows? Dann sein Name.
pub fn windows_on(b: &Block) -> Option<String> {
    let mut m = Mounts::default();
    m.read(&b.path, Path::new(PROBE), "ntfs-3g", OPTIONS).ok()?;
    find(Path::new(PROBE), "Windows/System32/config/SYSTEM")?;
    Some(if b.label.is_empty() { "Windows".into() } else { format!("Windows ({})", b.label) })
}

/// Liest die Registrierung unter `root`.
fn registry(root: &Path) -> Result<Origin> {
    let config = find(root, "Windows/System32/config").context("Registrierung fehlt")?;
    let mut o = Origin::default();
    let h = hive(&config, "SYSTEM")?.1;
    if let Ok(k) = h.open("MountedDevices") {
        h.values(k)?.into_iter().for_each(|v| o.device(&v.name, v.data));
    }
    let number = |path: &str, name: &str| h.open(path).and_then(|k| h.number(k, name)).ok().flatten();
    let set = number("Select", "Current").filter(|n| *n > 0).unwrap_or(1);
    let zone = format!("ControlSet{set:03}\\Control\\TimeZoneInformation");
    o.utc = number(&zone, "RealTimeIsUniversal") == Some(1);
    o.bias = number(&zone, "ActiveTimeBias").map(u32::cast_signed);
    let text = |h: &Hive, path: &str, name: &str| h.open(path).and_then(|k| h.string(k, name)).ok().flatten().unwrap_or_default();
    o.hostname = text(&h, &format!("ControlSet{set:03}\\Control\\ComputerName\\ComputerName"), "ComputerName");
    // Ohne fehlt nur der genaue Name von Windows
    if let Ok((_, h)) = hive(&config, "SOFTWARE") {
        o.version = foreign::version(|n| text(&h, "Microsoft\\Windows NT\\CurrentVersion", n));
    }
    Ok(o)
}

/// Warum nicht alles auf der Platte stehen könnte.
fn unclean(dev: &str) -> Option<&'static str> {
    match Command::new("ntfs-3g.probe").args(["--readwrite", dev]).output().ok()?.status.code()? {
        14 => Some("Windows ist im Ruhezustand oder Schnellstart. Geöffnete Dateien können fehlen"),
        15 => Some("Windows wurde nicht heruntergefahren. Zuletzt geänderte Dateien können fehlen"),
        _ => None,
    }
}

/// Beschreibt eine Platte wie Windows selbst. Als Buchstabe dient vorerst der
/// Ordner, in dem ein Volume hier liegt.
fn described(number: usize, d: &Block, m: &mut Mounts, system: &str, warnings: &mut Vec<String>) -> PsDisk {
    let hex = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0);
    let mut partitions = vec![];
    for b in d.children.iter().filter(|b| b.kind == "part") {
        let name = b.path.trim_start_matches("/dev/");
        let mbr = d.pttype == "dos";
        // Entsperrt liegt das Volume eine Ebene tiefer
        let v = b.children.first().unwrap_or(b);
        let mut p = PsPart {
            number: sys(name, "partition"),
            offset: sys(name, "start") * 512,
            size: b.bytes(),
            gpt_type: if mbr { String::new() } else { b.parttype.clone() },
            mbr_type: if mbr { hex(&b.parttype).into() } else { 0 },
            active: mbr && hex(&b.partflags) & 0x80 != 0,
            guid: b.partuuid.clone(),
            fs: if v.fstype == "vfat" { "FAT32".into() } else { v.fstype.clone() },
            label: v.label.clone(),
            ..PsPart::default()
        };
        let role = foreign::role(&p);
        if ["esp", "msr", "recovery"].contains(&role) {
            partitions.push(p);
            continue;
        }
        if v.fstype == "ntfs" {
            let dir = Path::new(SOURCE).join(partitions.len().to_string()).join(number.to_string());
            match m.read(&v.path, &dir, "ntfs-3g", OPTIONS) {
                Ok(()) => {
                    if let Ok(s) = rustix::fs::statvfs(&dir) {
                        let bytes = |n: u64| i64::try_from(n * s.f_frsize).unwrap_or(0);
                        (p.vsize, p.free) = (bytes(s.f_blocks), bytes(s.f_bfree));
                    }
                    // „System-reserviert“ hat auch unter Windows keinen Buchstaben
                    if v.path == system || !(p.active && find(&dir, "bootmgr").is_some()) {
                        p.letter = dir.to_string_lossy().into();
                    }
                    if let Some(w) = unclean(&v.path).filter(|w| !warnings.iter().any(|x| x == w)) {
                        warnings.push(w.into());
                    }
                }
                Err(e) => warnings.push(format!("{} ({}) nicht lesbar und nicht enthalten: {e:#}", v.path, v.label)),
            }
        } else if v.fstype == "BitLocker" {
            warnings.push(format!("{} ist mit BitLocker verschlüsselt und nicht enthalten", v.path));
        } else if v.fstype.eq_ignore_ascii_case("refs") {
            warnings.push(format!("{} hat das Dateisystem ReFS und ist nicht enthalten. Das kann nur das Windows-Rettungssystem", v.path));
        }
        partitions.push(p);
    }
    PsDisk {
        number: number as i64,
        size: d.bytes(),
        style: if d.pttype == "dos" { "MBR".into() } else { d.pttype.to_uppercase() },
        model: d.model.trim().into(),
        serial: d.serial.trim().into(),
        signature: if d.pttype == "dos" { hex(&d.ptuuid) } else { 0 },
        partitions,
        ..PsDisk::default()
    }
}

pub fn open(system: &str) -> Result<Offline> {
    let (mut m, mut warnings) = (Mounts::default(), vec![]);
    let all = tree()?;
    let inside = all.iter().filter(|d| d.is_disk() && d.tran != "usb").enumerate();
    let disks: Vec<_> = inside.map(|(i, d)| described(i, d, &mut m, system, &mut warnings)).collect();
    let root = m.place_of(system).context("Windows nicht lesbar")?;
    let origin = registry(&root).unwrap_or_else(|e| {
        warnings.push(format!("Registrierung nicht lesbar: {e:#}"));
        Origin::default()
    });
    let f = foreign::describe(disks, &origin, &root.to_string_lossy());
    warnings.extend(f.warnings);
    let bias = origin.bias.unwrap_or(0);
    // Linux hält die Uhr des Rechners für UTC, Windows stellt sie auf seine Ortszeit
    let clock = if origin.utc { 0 } else { i64::from(bias) * 60 };
    Ok(Offline {
        machine: f.layout,
        hostname: origin.hostname,
        version: if origin.version.is_empty() { "Windows".into() } else { origin.version },
        zones: vec![Zone { from: 0, offset: -bias * 60 }],
        now: origin.bias.map(|_| jiff::Timestamp::now().as_second() + clock),
        paths: f.source.into_iter().collect::<HashMap<_, _>>(),
        warnings,
        mounts: Box::new(m),
    })
}

/// Gibt entsperrte Laufwerke wieder frei, damit die Platte überschrieben
/// werden kann.
pub fn lock() {
    let names = fs::read_dir("/dev/mapper").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    for n in names.filter(|n| n.starts_with(UNLOCKED)) {
        let _ = run("cryptsetup", &["close", &n]);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recovery_ids() {
        let t = "Keyslots:\n 0: VMK\n\tGUID:   \t1a2b3c4d-1111-2222-3333-444455556666\n\tProtection:\tVMK protected with recovery passphrase\n\
            1: VMK\n\tGUID:\t99999999-1111-2222-3333-444455556666\n\tProtection:\tVMK protected with TPM\n";
        assert_eq!(super::key_ids(t), ["1A2B3C4D"]);
    }
}
