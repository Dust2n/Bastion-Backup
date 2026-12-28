//! Anmelden am Server, als Dienst einrichten und aktualisieren.

use crate::VERSION;
use crate::client::{Client, clean_fingerprint};
use crate::config::Config;
use crate::report::{Outcome, Report};
use crate::say;
use crate::system::{self, PROGRAM, arch, config_path, hostname, nics};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Default)]
pub struct Target {
    pub server: String,
    pub token: String,
    pub fingerprint: String,
}

/// Adressen und Netzwerkkarten für Anmeldung und Meldung.
pub fn addresses() -> (Vec<String>, Vec<String>) {
    let nics = nics();
    let ips = nics.iter().flat_map(|n| &n.ips).map(|(ip, _)| ip.to_string()).collect();
    (ips, nics.into_iter().map(|n| n.mac).filter(|m| !m.is_empty()).collect())
}

fn sign_up(t: &Target) -> Result<Config> {
    #[derive(Deserialize)]
    struct Reply {
        agent_id: String,
        secret: String,
        #[serde(default)]
        signing_key: String,
    }
    let (ips, macs) = addresses();
    let body = json!({"token": t.token, "hostname": hostname(), "os": std::env::consts::OS, "arch": arch(), "version": VERSION,
        "ips": ips, "macs": macs});
    let c = Client::new(&t.server, &t.fingerprint, String::new())?;
    let r: Option<Reply> = c.post("/api/agent/enroll", &body, Duration::from_secs(60))?;
    let r = r.context("leere Antwort")?;
    Ok(Config {
        server: t.server.clone(),
        fingerprint: clean_fingerprint(&t.fingerprint),
        agent_id: r.agent_id,
        secret: r.secret,
        signing_key: r.signing_key,
        ..Config::default()
    })
}

/// Meldet nur an, ohne Dienst.
pub fn enroll(t: &Target) -> Result<()> {
    let c = sign_up(t)?;
    c.save()?;
    println!("Agent angemeldet als {}, Konfiguration: {}", c.agent_id, config_path().display());
    Ok(())
}

pub fn install(t: &Target, force: bool) -> Result<()> {
    let me = std::env::current_exe()?;
    let program = system::install_dir().join(PROGRAM);
    let old = Config::load().ok().filter(|c| !c.agent_id.is_empty());
    let print = old.as_ref().map(|c| c.fingerprint.clone());
    let replace = !same_file(&me, &program);
    let keep = old.filter(|c| !force && (t.token.is_empty() || c.server == t.server));
    let keep = if t.token.is_empty() { keep } else { keep.and_then(|c| known(c, &t.fingerprint)) };
    let renewed = keep.as_ref().is_some_and(|c| Some(&c.fingerprint) != print.as_ref());
    if let Some(c) = keep.as_ref().filter(|_| renewed) {
        c.save()?;
    }
    let keep = keep.is_some();
    if !keep {
        ensure!(!t.server.is_empty() && !t.token.is_empty(), "--server und --token sind für die Erstinstallation nötig");
        let c = sign_up(t).map_err(|e| diagnose(t, e)).context("Anmeldung am Server fehlgeschlagen")?;
        c.save()?;
        println!("Agent angemeldet als {}", c.agent_id);
    }
    if replace || !keep || renewed {
        // Ein laufender Dienst behielte sonst den alten Zugang
        system::stop_service();
    }
    if replace {
        copy(&me, &program).with_context(|| format!("Kopieren nach {}", program.display()))?;
    }
    system::install_service(&program).context("Dienst einrichten")?;
    println!("Bastion-Agent installiert und gestartet.");
    Ok(())
}

/// Der alte Zugang, wenn der Server ihn noch kennt. Ein neu aufgesetzter hat
/// dieselbe Adresse, aber weder das Zertifikat noch den Agent.
fn known(mut c: Config, print: &str) -> Option<Config> {
    let old = std::mem::replace(&mut c.fingerprint, clean_fingerprint(print));
    let test = c.client().and_then(|x| x.tell("/api/agent/chunks/missing", &json!([]), Duration::from_secs(30)));
    match test.as_ref().err().map(crate::client::status) {
        Some(Some(401)) => None,
        // Nicht erreichbar sagt nichts über den Zugang
        Some(None | Some(500..)) => Some(Config { fingerprint: old, ..c }),
        // Jede andere Absage kommt erst nach der Anmeldung
        _ => Some(c),
    }
}

/// Sagt, woran die Anmeldung scheitert: Name, Netz oder Zertifikat.
fn diagnose(t: &Target, e: anyhow::Error) -> anyhow::Error {
    if crate::client::status(&e).is_some() {
        return e; // der Server hat geantwortet
    }
    let rest = t.server.split_once("://").map_or(&*t.server, |(_, r)| r);
    let addr = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match addr.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.trim_matches(['[', ']']), p.parse().unwrap_or(443)),
        _ => (addr.trim_matches(['[', ']']), 443),
    };
    if host.is_empty() {
        return anyhow!("Server-Adresse {:?} ungültig", t.server);
    }
    let Ok(all) = (host, port).to_socket_addrs() else {
        return anyhow!(
            "Servername {host} ist auf diesem Rechner nicht auflösbar (DNS prüfen oder IP-Adresse als Server-Adresse verwenden)"
        );
    };
    if !all.into_iter().any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(10)).is_ok()) {
        return anyhow!(
            "Server {host}:{port} ist von diesem Rechner aus nicht erreichbar – Firewall auf dem Server (eingehend TCP {port}) bzw. im Netz prüfen"
        );
    }
    e.context(format!(
        "Verbindung zu {host}:{port} – bei einem Zertifikatsfehler fängt ein Proxy die Verbindung ab oder das Zertifikat wurde erneuert"
    ))
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

fn with(p: &Path, end: &str) -> PathBuf {
    PathBuf::from(format!("{}{end}", p.display()))
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    let tmp = with(to, ".new");
    std::io::copy(&mut File::open(from)?, &mut program_file(&tmp)?)?;
    if to.exists() {
        fs::rename(to, with(to, ".old"))?;
    }
    Ok(fs::rename(&tmp, to)?)
}

fn program_file(p: &Path) -> Result<File> {
    let _ = fs::remove_file(p);
    Ok(system::executable(OpenOptions::new().write(true).create_new(true)).open(p)?)
}

/// Sagt dem Server, dass dieser Agent geht. Das Entfernen klappt auch ohne.
pub fn goodbye(reason: &str) {
    if let Some(c) = Config::load().ok().filter(|c| !c.agent_id.is_empty()).and_then(|c| c.client().ok()) {
        let _ = c.tell("/api/agent/goodbye", &json!({"reason": reason}), Duration::from_secs(10));
    }
}

#[derive(Deserialize)]
struct Update {
    version: String,
    path: String,
    sha256: String,
    signature: String,
}

/// Lädt eine neue Version, prüft die Unterschrift und tauscht das Programm.
pub fn update(cfg: &Config, c: &Client, rep: &Report, p: Value) -> Result<Outcome> {
    let p: Update = serde_json::from_value(p)?;
    if p.version == VERSION {
        return Ok(Outcome::ok(format!("bereits Version {VERSION}")));
    }
    verify(&cfg.signing_key, &p.sha256, &p.signature)?;
    say!(rep, "Lade Version {}", p.version);
    let me = std::env::current_exe()?;
    let tmp = with(&me, ".download");
    let r = download(c, &p, &tmp).and_then(|()| {
        let old = with(&me, ".old");
        fs::rename(&me, &old)?;
        fs::rename(&tmp, &me).inspect_err(|_| _ = fs::rename(&old, &me))?;
        Ok(())
    });
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r?;
    Ok(Outcome::ok(format!("aktualisiert auf {}, Dienst startet neu", p.version)))
}

fn verify(key: &str, sha256: &str, signature: &str) -> Result<()> {
    let key = STANDARD.decode(key).ok().filter(|k| k.len() == 32).context("kein gültiger Signaturschlüssel hinterlegt")?;
    let sig = STANDARD.decode(signature).unwrap_or_default();
    let ok = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key).verify(sha256.as_bytes(), &sig);
    if ok.is_err() {
        bail!("Signatur des Updates ungültig");
    }
    Ok(())
}

fn download(c: &Client, p: &Update, to: &Path) -> Result<()> {
    let mut r = c.send(Method::GET, &p.path, None, Duration::from_secs(3600))?;
    let (mut f, mut hash, mut buf) = (program_file(to)?, ring::digest::Context::new(&ring::digest::SHA256), vec![0; 1 << 20]);
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        f.write_all(&buf[..n])?;
    }
    f.sync_all()?;
    let got = bastion_core::hex(hash.finish().as_ref());
    ensure!(got == p.sha256, "Prüfsumme des Updates falsch");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn signed_updates_only() {
        let k = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let public = STANDARD.encode(k.public_key());
        let good = STANDARD.encode(k.sign(b"abc"));
        verify(&public, "abc", &good).unwrap();
        assert!(verify(&public, "abd", &good).is_err());
        assert!(verify(&public, "abc", "").is_err());
        assert!(verify("", "abc", &good).is_err());
    }
}
