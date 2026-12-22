//! Probestück: Bastion-Sicherungen ohne Server in Rust.

mod backup;
mod bundle;
mod chunker;
mod model;
mod restore;
mod walk;

use anyhow::{Context, Result, bail};
use std::path::PathBuf;

const HELP: &str = "bastion-rs backup --to ORDNER --path PFAD [--path PFAD]...
bastion-rs restore DATEI --to ORDNER [--full]
bastion-rs check DATEI
Das Passwort kommt aus BASTION_FILE_PASSPHRASE.";

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let cmd = args.next().unwrap_or_default();
    let (mut to, mut paths, mut file, mut full) = (None, vec![], None, false);
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--to") => to = args.next().map(PathBuf::from),
            Some("--path") => paths.push(PathBuf::from(args.next().context(HELP)?)),
            Some("--full") => full = true,
            Some(f) if !f.starts_with("--") && file.is_none() => file = Some(f.to_owned()),
            _ => bail!(HELP),
        }
    }
    let pass = std::env::var("BASTION_FILE_PASSPHRASE").context("BASTION_FILE_PASSPHRASE fehlt")?;
    match (cmd.to_str(), to, file) {
        (Some("backup"), Some(to), None) if !paths.is_empty() => println!("Fertig: {}", backup::run(&to, &paths, &pass)?.display()),
        (Some("restore"), Some(to), Some(f)) => restore::run(&f, &to, full, &pass)?,
        (Some("check"), None, Some(f)) => println!("In Ordnung: {} Blöcke", bundle::Reader::open(&f, &pass)?.verify()?),
        _ => bail!(HELP),
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("Fehler: {e:#}");
        std::process::exit(1);
    }
}
