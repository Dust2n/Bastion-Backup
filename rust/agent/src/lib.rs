//! Läuft auf jedem gesicherten Rechner. Der Server nutzt davon `direct`.

mod agent;
mod backup;
mod browse;
mod client;
mod clock;
mod config;
pub mod direct;
mod exclude;
mod foreign;
mod hardware;
#[cfg(windows)]
mod hyperv;
#[cfg(windows)]
mod import;
mod install;
mod offline;
#[cfg(unix)]
mod proxmox;
mod report;
mod rescue;
mod restore;
mod system;
mod target;
mod upload;
mod vm;
mod vmware;
mod walk;

use anyhow::{Context, Result, bail, ensure};
use bastion_core::bundle::{MIN_PASS, is_public};
use config::Config;
use report::Log;
use std::io::{IsTerminal, Write, stdin, stdout};
use std::path::Path;

/// `tools/release-rust.sh` gibt die Version vor.
pub const VERSION: &str = match option_env!("BASTION_VERSION") {
    Some(v) => v,
    None => "0.0.0-rust",
};

const HELP: &str = "Verwendung:
  bastion-agent install --server https://server:8443 --token TOKEN [--fingerprint SHA256] [--force]
  bastion-agent enroll --server ... --token ... [--fingerprint ...]   nur anmelden, kein Dienst
  bastion-agent uninstall
  bastion-agent run                 im Vordergrund ausführen (sonst als Dienst)
  bastion-agent status
  bastion-agent backup-file [--to ORDNER] [--path PFAD]...
                                    ohne Server in eine Exportdatei sichern (ganzes System oder nur PFAD)
  bastion-agent check-file DATEI    Exportdatei vollständig lesen und prüfen
  bastion-agent restore-file DATEI --to ORDNER [--full]
                                    Exportdatei in einen Ordner zurückspielen
  bastion-agent rescue [--auto]     im Rettungssystem: ganzes System oder VM auf diesen Rechner zurückspielen
  bastion-agent version
Das Passwort einer Exportdatei kann auch in BASTION_FILE_PASSPHRASE stehen.";

/// Angaben nach dem Befehl: `--name wert`, `--name=wert` oder `-name wert`.
#[derive(Default)]
struct Args {
    named: Vec<(String, String)>,
    plain: Vec<String>,
}

impl Args {
    fn parse(args: impl Iterator<Item = String>, flags: &[&str], values: &[&str]) -> Result<Self> {
        let (mut out, mut args) = (Self::default(), args);
        while let Some(a) = args.next() {
            let Some(n) = a.strip_prefix("--").or_else(|| a.strip_prefix('-')).filter(|n| !n.is_empty()) else {
                out.plain.push(a);
                continue;
            };
            let (n, v) = n.split_once('=').map_or((n, None), |(n, v)| (n, Some(v.to_owned())));
            if flags.contains(&n) {
                out.named.push((n.into(), String::new()));
            } else if values.contains(&n) {
                let v = v.or_else(|| args.next()).with_context(|| format!("Wert für --{n} fehlt"))?;
                out.named.push((n.into(), v));
            } else {
                bail!("--{n} gibt es hier nicht\n\n{HELP}");
            }
        }
        Ok(out)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.named.iter().rfind(|(n, _)| n == name).map(|(_, v)| &**v)
    }

    fn file(&self) -> Result<&str> {
        let [f] = &self.plain[..] else { bail!(HELP) };
        Ok(f)
    }
}

fn ask(question: &str, hidden: bool) -> Result<String> {
    ensure!(stdin().is_terminal(), "Eingabe nicht möglich. Bitte BASTION_FILE_PASSPHRASE und --to angeben");
    print!("{question} ");
    stdout().flush()?;
    let mut line = String::new();
    let r = {
        let _hidden = hidden.then(system::Hidden::new).transpose()?;
        stdin().read_line(&mut line)
    };
    if hidden {
        println!();
    }
    ensure!(r? > 0, "abgebrochen");
    Ok(line.trim_end_matches(['\r', '\n']).into())
}

/// Passwort einer vorhandenen Exportdatei oder, zweimal gefragt, einer neuen.
fn passphrase(file: Option<&str>) -> Result<String> {
    if file.is_some_and(is_public) {
        return Ok(String::new());
    }
    if let Some(p) = std::env::var("BASTION_FILE_PASSPHRASE").ok().filter(|p| !p.is_empty()) {
        return Ok(p);
    }
    if file.is_some() {
        return ask("Passwort:", true);
    }
    println!("Das Passwort verschlüsselt die Datei. Ohne das Passwort lässt sie sich nicht wiederherstellen.");
    loop {
        let p = ask("Passwort:", true)?;
        if p.chars().count() < MIN_PASS {
            println!("Zu kurz, mindestens {MIN_PASS} Zeichen.");
        } else if ask("Passwort wiederholen:", true)? != p {
            println!("Die beiden Eingaben stimmen nicht überein.");
        } else {
            return Ok(p);
        }
    }
}

fn target(a: &Args) -> install::Target {
    let get = |n| a.get(n).unwrap_or_default().to_owned();
    install::Target { server: get("server"), token: get("token"), fingerprint: get("fingerprint") }
}

fn serve() -> Result<()> {
    let dir = system::state_dir();
    system::private_dir(&dir)?;
    let log = Log::new(Some(&dir.join("agent.log")), true);
    let cfg = Config::load()
        .context("Keine Konfiguration. Zuerst 'bastion-agent install' ausführen")
        .inspect_err(|e| log.line(&format!("{e:#}")))?;
    // Ein Absturz soll im Protokoll stehen, nicht nur auf dem Bildschirm
    let out = log.clone();
    std::panic::set_hook(Box::new(move |p| out.line(&format!("interner Fehler: {p}"))));
    agent::Agent::new(cfg, log)?.run();
    Ok(())
}

fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_default();
    let server = ["server", "token", "fingerprint"];
    match &*cmd {
        "enroll" => install::enroll(&target(&Args::parse(args, &[], &server)?)),
        "install" => {
            let a = Args::parse(args, &["force"], &server)?;
            install::install(&target(&a), a.get("force").is_some())
        }
        "uninstall" => {
            install::goodbye("auf dem Rechner deinstalliert");
            system::uninstall();
            println!("Bastion-Agent entfernt.");
            Ok(())
        }
        "run" => system::run_service(serve, agent::stop),
        "status" => {
            let c = Config::load().context("nicht angemeldet")?;
            println!("Server:  {}\nAgent:   {}\nVersion: {VERSION} ({}/{})", c.server, c.agent_id, std::env::consts::OS, system::arch());
            Ok(())
        }
        "backup-file" => {
            let a = Args::parse(args, &[], &["to", "path"])?;
            let to = match a.get("to") {
                Some(t) => t.to_owned(),
                None => ask(&format!("Zielordner, zum Beispiel {}:", if cfg!(windows) { "E:\\" } else { "/mnt/usb" }), false)?,
            };
            let paths = a.named.iter().filter(|(n, _)| n == "path").map(|(_, v)| v.clone()).collect();
            println!("\nFertig: {}", offline::backup(Path::new(&to), paths, &passphrase(None)?)?.display());
            Ok(())
        }
        "check-file" => {
            let a = Args::parse(args, &[], &[])?;
            println!("In Ordnung: {}", offline::check(a.file()?, &passphrase(Some(a.file()?))?)?);
            Ok(())
        }
        "restore-file" => {
            let a = Args::parse(args, &["full"], &["to"])?;
            offline::restore(a.file()?, Path::new(a.get("to").context(HELP)?), a.get("full").is_some(), &passphrase(Some(a.file()?))?)
        }
        "rescue" => rescue::run(Args::parse(args, &["auto"], &[])?.get("auto").is_some()),
        "version" => {
            println!("{VERSION}");
            Ok(())
        }
        _ => bail!("Bastion Backup Agent {VERSION}\n\n{HELP}"),
    }
}

/// Das Programm `bastion-agent`.
pub fn main() {
    if let Err(e) = run() {
        eprintln!("Fehler: {e:#}");
        std::process::exit(1);
    }
}
