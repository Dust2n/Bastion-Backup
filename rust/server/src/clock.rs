//! Uhrzeit, Zeitzone und Zeitserver dieses Rechners, über `timedatectl` und
//! systemd-timesyncd.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, json};
use crate::state::Server;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::json;
use std::fs;
use std::net::UdpSocket;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Nur diese Datei gehört Bastion, die übrigen Einstellungen bleiben.
const CONF: &str = "/etc/systemd/timesyncd.conf.d/bastion.conf";
const UNIT: &str = "/lib/systemd/system/systemd-timesyncd.service";
/// Sekunden zwischen 1900 (NTP) und 1970.
const ERA: i64 = 2_208_988_800;

fn run(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new("timeout").args(["20", program]).args(args).env("LC_ALL", "C.UTF-8").stdin(Stdio::null()).output()?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_owned();
    ensure!(out.status.success(), "{program}: {}", text(&out.stderr));
    Ok(text(&out.stdout))
}

/// Wert aus Zeilen der Form `Name=Wert`.
fn value<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix('=')).unwrap_or("").trim()
}

/// Die Zeitserver aus einer Datei von timesyncd. Eine leere Zeile verwirft die
/// davor.
fn listed(conf: &str) -> Vec<String> {
    let mut out = vec![];
    for v in conf.lines().filter_map(|l| l.trim().strip_prefix("NTP=")) {
        if v.trim().is_empty() {
            out.clear();
        }
        out.extend(v.split_whitespace().map(str::to_owned));
    }
    out
}

fn servers() -> Vec<String> {
    match fs::read_to_string(CONF) {
        Ok(c) => listed(&c),
        Err(_) => run("timedatectl", &["show-timesync"])
            .map(|t| value(&t, "SystemNTPServers").split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default(),
    }
}

pub fn show(_: &App, _: &Req, _: &User) -> Reply {
    let zone = jiff::tz::TimeZone::system().iana_name().unwrap_or("").to_owned();
    let t = match run("timedatectl", &["show"]) {
        Ok(t) => t,
        // Zum Beispiel in einem Container ohne systemd
        Err(e) => return json(&json!({"now": now(), "zone": zone, "zones": [], "error": format!("{e:#}")})),
    };
    let sync = run("timedatectl", &["show-timesync"]).unwrap_or_default();
    let zones = run("timedatectl", &["list-timezones"]).unwrap_or_default();
    let own = Path::new(UNIT).exists();
    // Der Kern hält die Uhr noch lange für abgeglichen, auch wenn der jetzige
    // Zeitserver nie geantwortet hat
    let synchronized = value(&t, "NTPSynchronized") == "yes" && (!own || !value(&sync, "NTPMessage").is_empty());
    json(&json!({"now": now(), "zone": value(&t, "Timezone"), "zones": zones.lines().collect::<Vec<_>>(),
        "ntp": value(&t, "NTP") == "yes", "synchronized": synchronized,
        // Mit chrony oder ntpd gehören die Zeitserver in deren Einstellungen
        "own_servers": own, "servers": servers(), "source": value(&sync, "ServerName"),
        "standard": value(&sync, "FallbackNTPServers")}))
}

/// Fragt einen Zeitserver und liefert, wie viele Sekunden er voraus ist.
fn ask(server: &str) -> Result<i64> {
    let s = UdpSocket::bind("[::]:0").or_else(|_| UdpSocket::bind("0.0.0.0:0"))?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    s.connect((server, 123)).ok().context("nicht erreichbar oder Name unbekannt")?;
    let mut b = [0; 48];
    b[0] = 0x23; // Version 4, Client
    s.send(&b)?;
    let n = s.recv(&mut b).ok().context("antwortet nicht")?;
    Ok(answered(&b[..n])? - now())
}

/// Die Uhrzeit aus der Antwort eines Zeitservers.
fn answered(b: &[u8]) -> Result<i64> {
    ensure!(b.len() >= 48 && b[0] & 7 == 4, "antwortet nicht als Zeitserver");
    ensure!(b[0] >> 6 != 3 && (1..16).contains(&b[1]), "hat selbst keine genaue Uhrzeit");
    let t = u32::from_be_bytes(b[40..44].try_into()?);
    // Ab 2036 beginnt die Zählung von vorn
    Ok(i64::from(t) - ERA + if t < 1 << 31 { 1 << 32 } else { 0 })
}

fn check_server(name: &str) -> Result<()> {
    let fine = name.len() <= 253 && !name.starts_with('-') && name.chars().all(|c| c.is_ascii_alphanumeric() || ".:-".contains(c));
    ensure!(fine, "Zeitserver \"{name}\": nur Name oder IP-Adresse angeben");
    Ok(())
}

/// Wer die Uhr weit vorstellt, hebt damit Sperrfristen auf. `seconds` zählt
/// alles Vorstellen von Hand zusammen, sonst ginge es in kleinen Schritten.
fn check_jump(s: &Server, seconds: i64) -> Result<()> {
    let locked = || s.db.count("SELECT COUNT(*) FROM snapshots WHERE deleted=0 AND locked_until>?", [now()]);
    ensure!(
        seconds <= 86400 || locked()? == 0,
        "Die Uhr ginge mehr als einen Tag vor, und damit endeten Sperrfristen von Backups. Das geht nur direkt am Server mit timedatectl."
    );
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Wish {
    zone: String,
    ntp: bool,
    servers: Vec<String>,
    /// Ortszeit `2027-01-02T14:05`, nur ohne Zeitserver.
    time: String,
}

fn set_time(s: &Server, text: &str) -> Result<()> {
    let t: jiff::civil::DateTime = text.parse().ok().context("Datum und Uhrzeit vollständig angeben")?;
    ensure!((2024..2100).contains(&t.year()), "Datum prüfen");
    let ahead = t.to_zoned_datetime(jiff::tz::TimeZone::system())?.timestamp().as_second() - now() + s.db.setting_int("clock_moved", 0);
    check_jump(s, ahead)?;
    let t = t.strftime("%Y-%m-%d %H:%M:%S").to_string();
    // Der Abgleich endet erst kurz nach dem Abschalten
    for _ in 0..20 {
        match run("timedatectl", &["set-time", &t]) {
            Err(e) if ["synchronization is enabled", "not finished"].iter().any(|t| format!("{e:#}").contains(t)) => {
                std::thread::sleep(Duration::from_millis(250))
            }
            Err(e) => return Err(e),
            Ok(_) => return Ok(s.db.set_setting("clock_moved", &ahead.to_string())?),
        }
    }
    bail!("Der automatische Abgleich ließ sich nicht abschalten")
}

/// Übernimmt die Angaben. Liefert, was dabei auffiel.
fn apply(s: &Server, w: &Wish) -> Result<String> {
    let old = run("timedatectl", &["show"])?;
    w.servers.iter().try_for_each(|n| check_server(n))?;
    ensure!(w.servers.len() <= 10, "Höchstens zehn Zeitserver");
    let mut notes = vec![];
    if w.ntp {
        for name in &w.servers {
            match ask(name) {
                Ok(ahead) => check_jump(s, ahead).with_context(|| name.clone())?,
                Err(e) => notes.push(format!("{name}: {e:#}")),
            }
        }
    }
    if !w.zone.is_empty() && w.zone != value(&old, "Timezone") {
        let zones = run("timedatectl", &["list-timezones"])?;
        ensure!(zones.lines().any(|z| z == w.zone), "Zeitzone {} ist nicht bekannt", w.zone);
        run("timedatectl", &["set-timezone", &w.zone])?;
        // Sonst gälte in Bastion bis zu fünf Minuten die alte
        jiff::tz::reset_system_time_zone_cache();
    }
    let changed = Path::new(UNIT).exists() && w.servers != servers();
    if changed {
        if w.servers.is_empty() {
            fs::remove_file(CONF).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })?;
        } else {
            fs::create_dir_all(Path::new(CONF).parent().context("Pfad")?)?;
            // Die leere Zeile verwirft, was in anderen Dateien steht
            fs::write(CONF, format!("# Von Bastion, Verwaltung → Allgemein\n[Time]\nNTP=\nNTP={}\n", w.servers.join(" ")))?;
        }
    }
    if w.ntp != (value(&old, "NTP") == "yes") {
        run("timedatectl", &["set-ntp", if w.ntp { "true" } else { "false" }])?;
    }
    if w.ntp && changed {
        run("systemctl", &["restart", "systemd-timesyncd"])?;
    }
    if !w.ntp && !w.time.is_empty() {
        set_time(s, &w.time)?;
    }
    Ok(notes.join("; "))
}

pub fn save(s: &App, r: &Req, u: &User) -> Reply {
    let w: Wish = r.json()?;
    let note = apply(s, &w).code(400)?;
    let how = match (w.ntp, w.servers.is_empty()) {
        (true, true) => "Zeitserver des Betriebssystems".into(),
        (true, false) => format!("Zeitserver {}", w.servers.join(", ")),
        (false, _) if w.time.is_empty() => "ohne Zeitserver".into(),
        (false, _) => format!("gestellt auf {}", w.time),
    };
    s.db.audit(&u.name, "clock", &format!("{}, {how}", w.zone));
    json(&json!({"ok": "1", "note": note}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads() {
        let t = "Timezone=Etc/UTC\nNTP=yes\nNTPSynchronized=no";
        assert_eq!((value(t, "Timezone"), value(t, "NTP"), value(t, "x")), ("Etc/UTC", "yes", ""));
        assert_eq!(listed("[Time]\nNTP=a b\nNTP=\nNTP=10.0.0.1 ntp.firma.example\n#NTP=c"), ["10.0.0.1", "ntp.firma.example"]);
        assert!(["10.0.0.1", "fd00::1", "ntp-1.firma.example"].iter().all(|n| check_server(n).is_ok()));
        assert!(["a b", "a\nFallbackNTP=x", "-x", "a;b", "http://x"].iter().all(|n| check_server(n).is_err()));
    }

    #[test]
    fn answers() {
        let mut b = [0; 48];
        (b[0], b[1]) = (0x24, 2);
        b[40..44].copy_from_slice(&u32::try_from(1_798_891_200 + ERA).unwrap().to_be_bytes());
        assert_eq!(answered(&b).unwrap(), 1_798_891_200);
        b[40..44].copy_from_slice(&5u32.to_be_bytes());
        assert_eq!(answered(&b).unwrap(), (1 << 32) - ERA + 5);
        b[0] = 0xe4;
        assert!(answered(&b).is_err() && answered(&b[..20]).is_err());
    }
}
