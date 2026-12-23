//! Alles, was vom Betriebssystem abhängt.

mod linux;

pub use linux::*;

use anyhow::{Context, Result, bail};
use bastion_core::layout::{Machine, Partition};
use nix::net::if_::InterfaceFlags;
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
        path: p.mount.clone(),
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
    let out = Command::new(name).args(args).stdin(Stdio::null()).output().with_context(|| name.to_owned())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_owned();
    if !out.status.success() {
        let all = [text(&out.stderr), text(&out.stdout)].join(" ");
        let why = if all.trim().is_empty() { out.status.to_string() } else { all.trim().to_owned() };
        bail!("{name} {}: {why}", args.first().unwrap_or(&""));
    }
    Ok(text(&out.stdout))
}

/// Führt das erste Programm aus, das es gibt und das gelingt.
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

pub fn hostname() -> String {
    rustix::system::uname().nodename().to_string_lossy().into_owned()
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

pub fn nics() -> Vec<Nic> {
    let mut out: Vec<Nic> = vec![];
    for a in nix::ifaddrs::getifaddrs().into_iter().flatten() {
        if a.flags.contains(InterfaceFlags::IFF_LOOPBACK) || !a.flags.contains(InterfaceFlags::IFF_UP) {
            continue;
        }
        let at = out.iter().position(|n| n.name == a.interface_name).unwrap_or_else(|| {
            out.push(Nic { name: a.interface_name.clone(), ..Nic::default() });
            out.len() - 1
        });
        let Some(addr) = a.address else { continue };
        if let Some(l) = addr.as_link_addr() {
            let mac = l.addr().filter(|m| *m != [0; 6]);
            out[at].mac = mac.map(|m| m.map(|b| format!("{b:02x}")).join(":")).unwrap_or_default();
        } else if let Some(v4) = addr.as_sockaddr_in() {
            let bits = a.netmask.and_then(|m| Some(u32::from(m.as_sockaddr_in()?.ip()).count_ones())).unwrap_or(32);
            if !v4.ip().is_link_local() {
                out[at].ips.push((v4.ip().into(), bits));
            }
        } else if let Some(v6) = addr.as_sockaddr_in6() {
            let bits = a.netmask.and_then(|m| Some(u128::from(m.as_sockaddr_in6()?.ip()).count_ones())).unwrap_or(128);
            if !v6.ip().is_unicast_link_local() {
                out[at].ips.push((v6.ip().into(), bits));
            }
        }
    }
    out
}

/// Schreibt eine Datei, die nur der Administrator lesen darf. Sie ist
/// immer ganz da: Ein Abbruch lässt die alte stehen.
pub fn write_private(p: &std::path::Path, b: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(d) = p.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    let tmp = p.with_extension("neu");
    let _ = std::fs::remove_file(&tmp);
    let mut f =
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).with_context(|| tmp.display().to_string())?;
    f.write_all(b)?;
    f.sync_all()?;
    Ok(std::fs::rename(&tmp, p)?)
}
