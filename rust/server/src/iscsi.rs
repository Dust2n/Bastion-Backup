//! iSCSI: Ein Laufwerk auf einem NAS verhält sich wie eine eingebaute
//! Festplatte. Hier steht nur das Verbinden, eingerichtet wird es in `disks`.
//!
//! Die Arbeit macht `iscsiadm` aus `open-iscsi`, das bei Ubuntu Server dabei
//! ist. Angemeldet wird erst, wenn der Speicherort gebraucht wird: So stört ein
//! NAS, das aus ist, den Start des Rechners nicht.

use crate::auth::User;
use crate::disks::{SETUP, run};
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::state::{Server, lock};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt;
use std::fs;
use std::net::ToSocketAddrs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// Hier merkt sich iscsiadm die Ziele, bis 2.1.9 noch unter /etc
const NODES: [&str; 2] = ["/var/lib/iscsi/nodes", "/etc/iscsi/nodes"];
const SESSIONS: &str = "/sys/class/iscsi_session";

/// Ein Ziel auf einem NAS: Adresse mit Port und Name (IQN).
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    portal: String,
    iqn: String,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} {}", self.portal, self.iqn)
    }
}

impl Target {
    fn new(portal: &str, iqn: &str) -> Result<Self> {
        // Der Name wird zu einem Ordner, siehe NODES
        let good = |c: char| c.is_ascii_alphanumeric() || ".:-_".contains(c);
        ensure!(["iqn.", "eui.", "naa."].iter().any(|p| iqn.starts_with(p)) && iqn.chars().all(good), "Ungültiger Name des Ziels: {iqn}");
        Ok(Self { portal: address(portal)?, iqn: iqn.into() })
    }

    /// Vorderer Teil der Adresse eines Speicherorts: `iscsi:PORTAL,IQN/KENNUNG`.
    pub fn parse(address: &str) -> Option<Self> {
        let (portal, iqn) = address.strip_prefix("iscsi:")?.split_once('/')?.0.split_once(',')?;
        Self::new(portal, iqn).ok()
    }

    pub fn prefix(&self) -> String {
        format!("iscsi:{},{}/", self.portal, self.iqn)
    }

    pub fn json(&self) -> Value {
        json!({"target": self.iqn, "address": self.portal})
    }

    fn admin(&self, args: &[&str]) -> Result<String> {
        run("iscsiadm", &[&["-m", "node", "-T", &self.iqn, "-p", &self.portal], args].concat())
    }

    /// Nummer der bestehenden Sitzung, zum Beispiel `session3`.
    fn session(&self) -> Option<String> {
        let names = fs::read_dir(SESSIONS).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        let mut names = names.filter(|n| text(Path::new(SESSIONS).join(n).join("targetname")) == self.iqn);
        names.next()
    }

    /// Schreibt die Einstellungen in die Datei von iscsiadm. Als Parameter
    /// stünde das Passwort für alle sichtbar in der Prozessliste.
    fn configure(&self, login: Option<(&str, &str)>) -> Result<()> {
        let mut files = vec![];
        for dir in NODES.map(|n| Path::new(n).join(&self.iqn)).iter().filter(|d| d.exists()) {
            records(dir, &mut files)?;
        }
        ensure!(!files.is_empty(), "iscsiadm hat das Ziel nicht gespeichert");
        for f in files {
            let old = fs::read_to_string(&f)?;
            fs::set_permissions(&f, fs::Permissions::from_mode(0o600))?;
            fs::write(&f, settings(&old, login))?;
        }
        Ok(())
    }

    /// Meldet sich an, wenn noch keine Sitzung besteht.
    pub fn login(&self) -> Result<()> {
        if self.session().is_some() {
            return Ok(());
        }
        ready()?;
        reach(&self.portal)?;
        match self.admin(&["--login"]) {
            Err(e) => explain(&e),
            Ok(_) => Ok(()),
        }
    }

    /// Die Laufwerke dieses Ziels, zum Beispiel `sdc`.
    fn disks(&self) -> Vec<String> {
        let names = fs::read_dir("/sys/block").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        let Some(session) = self.session() else { return vec![] };
        names.filter(|n| session_of(n).as_ref() == Some(&session)).collect()
    }

    /// Meldet sich ab und vergisst Ziel und Passwort.
    pub fn logout(&self) {
        let _ = self.admin(&["--logout"]);
        let _ = self.admin(&["-o", "delete"]);
    }
}

fn text(p: impl AsRef<Path>) -> String {
    fs::read_to_string(p).unwrap_or_default().trim().to_owned()
}

fn records(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(dir).with_context(|| dir.display().to_string())?.flatten() {
        if e.file_type()?.is_dir() {
            records(&e.path(), out)?;
        } else {
            out.push(e.path());
        }
    }
    Ok(())
}

/// Ersetzt in einer Datei von iscsiadm, was für Bastion gelten soll.
fn settings(old: &str, login: Option<(&str, &str)>) -> String {
    let mut own = vec![
        ("node.startup", "manual"),
        ("node.session.initial_login_retry_max", "1"),
        // Startet das NAS neu, wartet Linux so lange auf das Laufwerk. Mit den
        // üblichen zwei Minuten bräche jedes laufende Backup ab.
        ("node.session.timeo.replacement_timeout", "3600"),
    ];
    match login {
        Some((user, password)) => own.extend([
            ("node.session.auth.authmethod", "CHAP"),
            ("node.session.auth.username", user),
            ("node.session.auth.password", password),
        ]),
        None => own.push(("node.session.auth.authmethod", "None")),
    }
    let replaced = |l: &&str| {
        let key = l.split('=').next().unwrap_or("").trim();
        key != "node.session.auth.username" && key != "node.session.auth.password" && own.iter().all(|o| o.0 != key)
    };
    let (mut out, mut done) = (String::new(), false);
    for l in old.lines().filter(replaced) {
        if l.starts_with("# END") {
            own.iter().for_each(|(k, v)| out += &format!("{k} = {v}\n"));
            done = true;
        }
        out += &format!("{l}\n");
    }
    if !done {
        own.iter().for_each(|(k, v)| out += &format!("{k} = {v}\n"));
    }
    out
}

/// Adresse mit Port, ohne Angabe 3260.
fn address(a: &str) -> Result<String> {
    let a = a.trim();
    let good = |c: char| c.is_ascii_alphanumeric() || ".:-_[]".contains(c);
    ensure!(!a.is_empty() && !a.starts_with('-') && a.chars().all(good), "Adresse des NAS angeben, zum Beispiel 192.0.2.10");
    Ok(match a.rsplit_once(':') {
        // Mehrere Doppelpunkte ohne Klammern: eine IPv6-Adresse ohne Port
        Some((h, _)) if h.contains(':') && !a.starts_with('[') => format!("[{a}]:3260"),
        Some((h, p)) if !p.contains(']') => {
            ensure!(!h.is_empty() && p.parse::<u16>().is_ok(), "Ungültiger Port in {a}");
            a.into()
        }
        _ => format!("{a}:3260"),
    })
}

/// iscsiadm versucht es minutenlang. Das hier fällt nach Sekunden auf.
fn reach(portal: &str) -> Result<()> {
    let mut all = portal
        .to_socket_addrs()
        .with_context(|| format!("Der Name in {portal} ist nicht bekannt. Stattdessen die IP-Adresse eintragen"))?;
    let there = all.any(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(4)).is_ok());
    ensure!(there, "{portal} antwortet nicht. Ist das NAS eingeschaltet und iSCSI dort aktiv?");
    Ok(())
}

fn ready() -> Result<()> {
    run("iscsiadm", &["--version"]).context("Diesem Server fehlt das Paket open-iscsi. Installieren mit: sudo apt install open-iscsi")?;
    let _ = run("modprobe", &["iscsi_tcp"]);
    ensure!(Path::new("/sys/class/iscsi_transport/tcp").exists(), "Dem Linux-Kern dieses Servers fehlt iSCSI (Modul iscsi_tcp)");
    run("systemctl", &["start", "iscsid"]).map(drop)
}

/// So heißt dieser Server gegenüber dem NAS.
fn initiator() -> String {
    text("/etc/iscsi/initiatorname.iscsi").lines().find_map(|l| l.strip_prefix("InitiatorName=")).unwrap_or_default().trim().to_owned()
}

fn explain(e: &anyhow::Error) -> Result<()> {
    let t = format!("{e:#}");
    if t.contains("(15 -") {
        return Ok(()); // schon angemeldet
    }
    if t.contains("(24 -") || t.contains("authorization") {
        bail!(
            "Das NAS lehnt die Anmeldung ab. Benutzer und Passwort (CHAP) prüfen und auf dem NAS diesen Server zulassen: {}",
            initiator()
        );
    }
    if t.contains("No records found") {
        bail!("Dieser Server kennt das Ziel nicht mehr. Unter Speicherziel hinzufügen → iSCSI neu verbinden und die Daten behalten");
    }
    if t.contains("(8 -") {
        bail!("Das NAS antwortet nicht auf die Anmeldung");
    }
    bail!("Verbinden fehlgeschlagen: {t}")
}

/// Sitzung, über die ein Laufwerk verbunden ist.
fn session_of(disk: &str) -> Option<String> {
    let path = fs::canonicalize(Path::new("/sys/block").join(disk)).ok()?;
    let mut parts = path.iter().filter_map(|p| p.to_str());
    parts.find(|p| p.strip_prefix("session").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))).map(Into::into)
}

/// Das Ziel, auf dem ein Laufwerk liegt.
pub fn target_of(disk: &str) -> Option<Target> {
    let session = session_of(disk)?;
    let iqn = text(Path::new(SESSIONS).join(&session).join("targetname"));
    let link = Path::new(SESSIONS).join(&session).join("device");
    let connection = fs::read_dir(link).ok()?.flatten().find(|e| e.file_name().to_string_lossy().starts_with("connection"))?;
    let c = connection.path().join("iscsi_connection").join(connection.file_name());
    let (host, port) = (text(c.join("persistent_address")), text(c.join("persistent_port")));
    let host = if host.contains(':') { format!("[{host}]") } else { host };
    Target::new(&format!("{host}:{port}"), &iqn).ok()
}

// ---------- Schnittstelle ----------

#[derive(Deserialize, Default)]
#[serde(default)]
struct Ask {
    address: String,
    target: String,
    user: String,
    password: String,
}

/// Zeilen wie `192.0.2.10:3260,1 iqn.2000-01.example:nas`. Ist ein Ziel über
/// mehrere Adressen zu erreichen, zählt die eingegebene.
fn found(out: &str, asked: &str) -> Vec<Target> {
    let mut all: Vec<Target> = vec![];
    for l in out.lines() {
        let Some((portal, iqn)) = l.trim().split_once(' ') else { continue };
        let portal = portal.rsplit_once(',').map_or(portal, |p| p.0);
        let Ok(t) = Target::new(portal, iqn.trim()) else { continue };
        match all.iter_mut().find(|x| x.iqn == t.iqn) {
            Some(x) if t.portal == asked => *x = t,
            Some(_) => {}
            None => all.push(t),
        }
    }
    all
}

/// Fragt ein NAS nach seinen Zielen.
pub fn find(_: &App, r: &Req, _: &User) -> Reply {
    let q: Ask = r.json()?;
    let work = || -> Result<Vec<Target>> {
        let portal = address(&q.address)?;
        ready()?;
        reach(&portal)?;
        let out = run("iscsiadm", &["-m", "discovery", "-t", "sendtargets", "-o", "nonpersistent", "-p", &portal]);
        let all = match out {
            Ok(o) => found(&o, &portal),
            Err(e) if format!("{e:#}").contains("No portals found") => vec![],
            Err(e) => return explain(&e).map(|()| vec![]),
        };
        ensure!(!all.is_empty(), "Das NAS bietet diesem Server kein Ziel an. Auf dem NAS zulassen: {}", initiator());
        Ok(all)
    };
    let all = work().code(400)?;
    let list: Vec<_> = all.iter().map(|t| json!({"target": t.iqn, "address": t.portal, "connected": t.session().is_some()})).collect();
    json(&json!({"targets": list, "initiator": initiator()}))
}

/// Verbindet ein Ziel. Seine Laufwerke stehen danach bei den Festplatten.
pub fn connect(s: &App, r: &Req, u: &User) -> Reply {
    let q: Ask = r.json()?;
    let user = q.user.trim();
    if [user, &q.password].iter().any(|v| v.contains(['\n', '\r'])) || user.is_empty() != q.password.is_empty() {
        return fail(400, "Benutzer und Passwort angeben oder beides leer lassen");
    }
    let t = Target::new(&q.address, &q.target).code(400)?;
    let _one = lock(&SETUP);
    let work = || -> Result<Vec<String>> {
        if t.session().is_none() {
            ready()?;
            t.admin(&["-o", "new"])?;
            t.configure((!user.is_empty()).then_some((user, &*q.password)))?;
            t.login()?;
        }
        let begun = Instant::now();
        while t.disks().is_empty() {
            ensure!(begun.elapsed() < Duration::from_secs(15), "Auf diesem Ziel ist kein Laufwerk (LUN) für diesen Server freigegeben");
            std::thread::sleep(Duration::from_millis(300));
        }
        let _ = run("udevadm", &["settle", "-t", "10"]);
        Ok(t.disks())
    };
    let disks = work();
    if disks.is_err() && t.disks().is_empty() {
        t.logout();
    }
    let disks = disks.code(400)?;
    s.db.audit(&u.name, "iscsi_connect", &t.to_string());
    json(&json!({"disks": disks}))
}

/// Liegt ein Speicherort auf diesem Ziel? Im Zweifel ja.
pub fn wanted(s: &Server, t: &Target) -> bool {
    s.storages().map_or(true, |all| all.iter().any(|x| Target::parse(&x.address).is_some_and(|x| x.iqn == t.iqn)))
}

/// Trennt ein Ziel, das kein Speicherort benutzt.
pub fn disconnect(s: &App, r: &Req, u: &User) -> Reply {
    let q: Ask = r.json()?;
    let t = Target::new(&q.address, &q.target).code(400)?;
    let _one = lock(&SETUP);
    if wanted(s, &t) || crate::disks::busy(&t.disks())? {
        return fail(409, "Ein Laufwerk dieses Ziels wird benutzt");
    }
    t.logout();
    s.db.audit(&u.name, "iscsi_disconnect", &t.to_string());
    ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (a, want) in [
            (" 192.0.2.10 ", "192.0.2.10:3260"),
            ("nas01:3261", "nas01:3261"),
            ("2001:db8::1", "[2001:db8::1]:3260"),
            ("[2001:db8::1]:3261", "[2001:db8::1]:3261"),
            ("[2001:db8::1]", "[2001:db8::1]:3260"),
        ] {
            assert_eq!(address(a).unwrap(), want);
        }
        for a in ["", "-p", "nas 01", "nas:x", ":3260", "nas01/iqn"] {
            assert!(address(a).is_err(), "{a}");
        }
        let t = Target::new("192.0.2.10", "iqn.2000-01.example:nas.1").unwrap();
        assert_eq!(Target::parse(&(t.prefix() + "0123-ab")), Some(t));
        assert_eq!(Target::parse("0123-ab"), None);
        assert!(Target::new("nas", "iqn.2000-01.example:../../etc").is_err());
    }

    #[test]
    fn own_address_first() {
        let out =
            "10.0.0.1:3260,1 iqn.2000-01.example:a\n192.0.2.10:3260,1 iqn.2000-01.example:a\n[fe80::1]:3260,1 iqn.2000-01.example:b\n";
        let all = found(out, "192.0.2.10:3260");
        assert_eq!(all.iter().map(|t| &*t.portal).collect::<Vec<_>>(), ["192.0.2.10:3260", "[fe80::1]:3260"]);
    }

    #[test]
    fn record() {
        let old = "# BEGIN RECORD 2.1\nnode.name = x\nnode.startup = automatic\nnode.session.auth.password = alt\n# END RECORD\n";
        let new = settings(old, Some(("u", "a = b")));
        assert!(
            new.contains("node.name = x\n")
                && new.contains("node.startup = manual\n")
                && new.contains("node.session.auth.password = a = b\n")
        );
        assert!(!new.contains("automatic") && !new.contains("alt") && new.ends_with("# END RECORD\n"));
        let open = settings(&new, None);
        assert!(!open.contains("password") && open.contains("authmethod = None"));
    }
}
