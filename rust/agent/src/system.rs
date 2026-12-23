//! Alles, was vom Betriebssystem abhängt.

#[cfg_attr(windows, path = "system/windows.rs")]
#[cfg_attr(unix, path = "system/linux.rs")]
mod os;

pub use os::*;

use anyhow::{Context, Result, bail};
use bastion_core::layout::{Machine, Partition};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Ein Volume oder Ordner, der gesichert wird.
#[derive(Default)]
pub struct Source {
    /// Name in der Sicherung: `/home`
    pub key: String,
    pub path: String,
    pub fs: String,
    pub label: String,
    pub uuid: String,
    pub size: i64,
    pub used: i64,
}

/// Die Volumes, die zum Image eines Rechners gehören.
pub fn sources(m: &Machine) -> Vec<Source> {
    let source = |p: &Partition| Source {
        key: p.volume.clone(),
        path: if m.os == "windows" { format!("{}\\", p.mount) } else { p.mount.clone() },
        fs: p.fs.clone(),
        label: p.label.clone(),
        uuid: p.uuid.clone(),
        size: p.size,
        used: p.used,
    };
    m.disks.iter().flat_map(|d| &d.partitions).flat_map(Partition::all).filter(|p| !p.volume.is_empty()).map(source).collect()
}

/// Führt ein Programm aus. Der Fehler enthält, was es ausgegeben hat.
pub fn run(name: &str, args: &[&str]) -> Result<String> {
    let out = quiet(&mut Command::new(name)).args(args).stdin(Stdio::null()).output().with_context(|| name.to_owned())?;
    let text = |b: &[u8]| output(b).trim().to_owned();
    if !out.status.success() {
        let all = [text(&out.stderr), text(&out.stdout)].join(" ");
        let why = if all.trim().is_empty() { out.status.to_string() } else { all.trim().to_owned() };
        bail!("{name} {}: {why}", args.first().unwrap_or(&""));
    }
    Ok(text(&out.stdout))
}

/// Abweichender Ordner für Versuche.
fn home() -> Option<PathBuf> {
    std::env::var_os("BASTION_HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// Führt das erste Programm aus, das es gibt und das gelingt.
#[cfg(unix)]
pub fn first_ok(cmds: &[&[&str]]) -> Result<String> {
    let mut last = None;
    for c in cmds {
        match run(c[0], &c[1..]) {
            Ok(s) => return Ok(s),
            // Ein fehlendes Programm verdeckt keinen echten Fehler
            Err(e) if last.is_none() || e.downcast_ref::<std::io::Error>().is_none() => last = Some(e),
            Err(_) => {}
        }
    }
    Err(last.context("kein Programm angegeben")?)
}

/// Architektur, wie Server und Pakete sie nennen.
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        a => a,
    }
}

/// Netzwerkkarte, die in Betrieb ist.
#[derive(Default)]
pub struct Nic {
    pub name: String,
    pub mac: String,
    /// Adressen mit Länge des Netzes: `192.0.2.1/24`
    pub ips: Vec<(std::net::IpAddr, u32)>,
}

impl Nic {
    pub fn v4(&self) -> Vec<String> {
        self.ips.iter().filter(|(ip, _)| ip.is_ipv4()).map(|(ip, bits)| format!("{ip}/{bits}")).collect()
    }
}
