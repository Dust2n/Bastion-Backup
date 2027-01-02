//! Diagnosedaten als ZIP: alles, was bei der Fehlersuche hilft, wenn niemand
//! von außen auf den Server kommt. Geheimnisse und Inhalte von Sicherungen
//! sind nie dabei, Benutzernamen nur als Platzhalter.

use crate::anonym::Names;
use crate::auth::User;
use crate::db::now;
use crate::http::{App, Reply, Req, download};
use crate::jobs::{HOST, ONLINE, local};
use crate::state::{Server, hostname, lock};
use crate::{VERSION, admin, explore, jobs, machines, plans, restores};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;
use zip::ZipWriter;
use zip::write::{SimpleFileOptions, StreamWriter};

/// Vom Ende des Server-Protokolls.
const SERVER_LOG: u64 = 20 << 20;
/// So viele Agents gleichzeitig, jeder schickt höchstens ein Megabyte.
const AT_ONCE: usize = 16;
const DAYS: i64 = 30;

const README: &str = "Diagnosedaten von Bastion Backup

server.txt          Version, Betriebssystem, Speicher, Netzwerk und Dienst
server.log          Protokoll des Servers (das Ende davon)
journal.txt         Meldungen des Dienstes in den letzten 7 Tagen
kernel.txt          Warnungen des Betriebssystems
einstellungen.json  Einstellungen
systeme.json        Systeme, virtuelle Maschinen und ihr Zustand
plaene.json         Aufträge (Zeitpläne)
speicher.json       Speicherziele
vorgaenge.json      die letzten 1000 Vorgänge
vorgaenge/          Protokolle der letzten 100 und aller fehlgeschlagenen aus 30 Tagen (höchstens 300)
wiederherstellungen.json
audit.json          die letzten 2000 Einträge des Audit-Protokolls
messwerte.json      Auslastung des Servers in der letzten Stunde
agents/             Protokolle der verbundenen Agents (je das letzte Megabyte)
agents/LIESMICH.txt welche Agents fehlen und warum

Nicht enthalten: Passwörter, Schlüssel, Zugangscodes und Inhalte von Backups.
Benutzer heißen Benutzer-1, Benutzer-2 und so weiter, in allen Dateien gleich.
Das gilt auch für E-Mail-Adressen und die Ordner der Benutzer. Eingebaute
Konten wie admin und root bleiben. Wer dahinter steckt, steht hier nirgends.

Enthalten sind Namen von Rechnern, VMs, Aufträgen und Ordnern sowie
IP-Adressen. Auch darin kann ein Personenname stecken. Die Datei deshalb nur
an Personen geben, die das sehen dürfen.
";

/// Was ein Programm ausgibt. Hängt es, ist nach zehn Sekunden Schluss.
fn output(program: &str, args: &[&str]) -> String {
    let out = Command::new("timeout").args(["-k", "2", "10", program]).args(args).env("LC_ALL", "C.UTF-8").output();
    match out {
        Ok(o) => format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
        Err(e) => format!("{program}: {e}\n"),
    }
}

fn system(s: &Server) -> String {
    let mut t = format!(
        "Bastion-Server {VERSION}\nRechner: {}\nErstellt: {}\nDatenverzeichnis: {}\nAdresse für Agents: {}\nZertifikats-Fingerabdruck: {}\n",
        hostname(),
        local(now(), "%d.%m.%Y %H:%M:%S %:z"),
        s.dir.display(),
        s.public_url(),
        s.fingerprint()
    );
    let mut add = |title: &str, text: &str| _ = write!(t, "\n===== {title} =====\n{}\n", text.trim_end());
    for file in ["/etc/os-release", "/proc/uptime", "/proc/loadavg", "/proc/meminfo", "/proc/mounts"] {
        add(file, &fs::read_to_string(file).unwrap_or_else(|e| e.to_string()));
    }
    // Nur eigene Laufwerke: Eine Freigabe, die nicht antwortet, hielte alles auf
    for (program, args) in [
        ("uname", &["-a"][..]),
        ("df", &["-hTl"]),
        ("lsblk", &["-o", "NAME,SIZE,TYPE,FSTYPE,MOUNTPOINTS,MODEL,STATE"]),
        ("ip", &["-br", "address"]),
        ("ip", &["route"]),
        ("timedatectl", &["status"]),
        ("systemctl", &["status", "bastion-server", "--no-pager", "-n", "0"]),
    ] {
        add(&format!("{program} {}", args.join(" ")), &output(program, args));
    }
    let mut files: Vec<_> = fs::read_dir(&s.dir).into_iter().flatten().flatten().collect();
    files.sort_by_key(fs::DirEntry::file_name);
    let size = |e: &fs::DirEntry| e.metadata().map_or(0, |m| m.len());
    let list: String = files.iter().map(|e| format!("{:>14} {}\n", size(e), e.file_name().to_string_lossy())).collect();
    add("Datenverzeichnis", &list);
    t
}

fn tail(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut f = File::open(path).with_context(|| path.display().to_string())?;
    let size = f.metadata()?.len();
    f.seek(SeekFrom::Start(size.saturating_sub(max)))?;
    let mut out = vec![];
    f.take(max).read_to_end(&mut out)?;
    Ok(out)
}

/// Entfernt Passwörter und Zugangscodes, auch verschachtelte. Ob eines
/// gesetzt ist, bleibt zu sehen.
fn clean(v: &mut Value) {
    const SECRET: [&str; 5] = ["pass", "secret", "token", "code", "credential"];
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                let secret = !k.ends_with("_set") && SECRET.iter().any(|s| k.to_lowercase().contains(s));
                if secret && (v.is_string() || v.is_object() || v.is_array()) {
                    if *v != "" {
                        *v = json!("entfernt");
                    }
                } else {
                    clean(v);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(clean),
        _ => {}
    }
}

fn job_list(s: &Server) -> Result<Value> {
    Ok(json!(jobs::query(s, "", &[], 1000)?))
}

fn audit(s: &Server) -> Result<Value> {
    let sql = "SELECT time,COALESCE(user,''),COALESCE(action,''),COALESCE(detail,'') FROM audit ORDER BY id DESC LIMIT 2000";
    Ok(json!(s.db.rows(sql, [], |r| {
        let time = local(r.get(0)?, "%Y-%m-%d %H:%M:%S");
        Ok(json!({"time": time, "user": r.get::<_, String>(1)?, "action": r.get::<_, String>(2)?, "detail": r.get::<_, String>(3)?}))
    })?))
}

fn systems(s: &Server) -> Result<Value> {
    let (agents, health) = machines::overview(s)?;
    Ok(json!({"agents": agents, "health": health}))
}

/// Protokolle einzelner Vorgänge: Dateiname und Inhalt.
fn job_logs(s: &Server, names: &mut Names) -> Result<Vec<(String, String)>> {
    let sql = format!(
        "SELECT j.id,j.type,j.status,{HOST},j.created,j.started,j.finished,COALESCE(j.message,''),j.params,j.log
         FROM jobs j LEFT JOIN agents a ON a.id=j.agent_id
         WHERE j.id IN (SELECT id FROM jobs ORDER BY id DESC LIMIT 100)
         OR (j.status='failed' AND j.created>?) ORDER BY j.id DESC LIMIT 300"
    );
    Ok(s.db.rows(&sql, [now() - DAYS * 86400], |r| {
        let text = |i| r.get::<_, String>(i);
        let time = |i| r.get::<_, i64>(i).map(|t| if t > 0 { local(t, "%d.%m.%Y %H:%M:%S") } else { "-".into() });
        let (id, kind, status) = (r.get::<_, i64>(0)?, text(1)?, text(2)?);
        let mut params: Value = serde_json::from_str(&text(8)?).unwrap_or_default();
        clean(&mut params);
        names.value(&mut params);
        let body = format!(
            "Vorgang {id}: {kind}, {status}\nSystem: {}\nAngelegt: {}  Begonnen: {}  Beendet: {}\nMeldung: {}\nAngaben: {params}\n\n{}",
            text(3)?,
            time(4)?,
            time(5)?,
            time(6)?,
            text(7)?,
            text(9)?
        );
        Ok((format!("vorgaenge/{id}-{kind}-{status}.txt"), body))
    })?)
}

/// Nur Zeichen, die in jedem Dateinamen gehen.
fn plain(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect()
}

/// Alle Benutzer, die der Server kennt.
fn names(s: &Server) -> Result<Names> {
    let mut out = Names::default();
    let sql = "SELECT name FROM users UNION SELECT user FROM audit UNION SELECT created_by FROM jobs UNION SELECT user FROM restores
        UNION SELECT user FROM deletion_requests UNION SELECT decided_by FROM deletion_requests UNION SELECT username FROM credentials
        UNION SELECT username FROM storages UNION SELECT username FROM acronis_sources
        UNION SELECT json_extract(remote,'$.user') FROM agents WHERE json_valid(remote)
        UNION SELECT json_extract(params,'$.share_user') FROM jobs WHERE json_valid(params) UNION SELECT value FROM settings WHERE key='smtp_user'";
    for name in s.db.column::<Option<String>>(sql, [])?.into_iter().flatten() {
        out.add(&name);
    }
    Ok(out)
}

struct Zip<'a>(ZipWriter<StreamWriter<&'a mut dyn Write>>, Names);

impl Zip<'_> {
    fn add(&mut self, name: &str, text: &str) -> Result<()> {
        let (name, text) = (self.1.text(name), self.1.text(text));
        self.put(&name, &text)
    }

    fn put(&mut self, name: &str, text: &str) -> Result<()> {
        self.0.start_file(name, SimpleFileOptions::default())?;
        Ok(self.0.write_all(text.as_bytes())?)
    }

    /// Geht ein Teil nicht, steht der Grund in der Datei. Der Rest hilft trotzdem.
    fn json(&mut self, name: &str, v: Result<Value>) -> Result<()> {
        let mut v = v.unwrap_or_else(|e| json!({"error": format!("{e:#}")}));
        clean(&mut v);
        self.1.value(&mut v);
        self.put(name, &serde_json::to_string_pretty(&v)?)
    }
}

fn agents(s: &App, z: &mut Zip) -> Result<()> {
    let sql = "SELECT id,COALESCE(hostname,''),last_seen FROM agents
        WHERE removed=0 AND COALESCE(imported,0)=0 AND COALESCE(proxy,'')='' ORDER BY lower(hostname)";
    let all = s.db.rows(sql, [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?;
    let mut note = String::from(
        "Protokolle von Agents, die hier fehlen, liegen auf dem Rechner selbst:\nWindows: C:\\ProgramData\\Bastion\\agent.log\nLinux:   /var/lib/bastion/agent.log\n\n",
    );
    let (on, off): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| now() - a.2 < ONLINE);
    for (_, name, seen) in &off {
        let seen = if *seen > 0 { local(*seen, "zuletzt verbunden am %d.%m.%Y %H:%M") } else { "noch nie verbunden".into() };
        _ = writeln!(note, "{name}: offline, {seen}");
    }
    for some in on.chunks(AT_ONCE) {
        let ids: Vec<&str> = some.iter().map(|a| &*a.0).collect();
        for ((id, name, _), log) in some.iter().zip(explore::logs(s, &ids)) {
            match log {
                Ok(text) => z.add(&format!("agents/{}-{}.log", plain(name), id.get(..8).unwrap_or(id)), &text)?,
                Err(why) => _ = writeln!(note, "{name}: {why}"),
            }
        }
    }
    z.add("agents/LIESMICH.txt", &note)
}

fn pack(s: &App, w: &mut dyn Write) -> Result<()> {
    // Ohne die Namen ließen sie sich nicht ersetzen, dann lieber keine Datei
    let mut z = Zip(ZipWriter::new_stream(w), names(s).context("Benutzernamen")?);
    z.put("LIESMICH.txt", README)?;
    let log = tail(&s.dir.join("server.log"), SERVER_LOG);
    let log = log.map_or_else(|e| format!("{e:#}"), |b| String::from_utf8_lossy(&b).into_owned());
    let journal = ["-u", "bastion-server", "--since", "-7d", "-n", "20000", "--no-pager", "-o", "short-iso"];
    let journal = output("journalctl", &journal);
    z.1.learn(&log);
    z.1.learn(&journal);
    z.add("server.txt", &system(s))?;
    z.add("server.log", &log)?;
    z.add("journal.txt", &journal)?;
    z.add("kernel.txt", &output("journalctl", &["-k", "-p", "warning", "-n", "2000", "--no-pager", "-o", "short-iso"]))?;
    z.json("einstellungen.json", Ok(admin::settings_list(s)))?;
    z.json("systeme.json", systems(s))?;
    z.json("plaene.json", plans::overview(s))?;
    z.json("speicher.json", admin::storage_list(s))?;
    z.json("vorgaenge.json", job_list(s))?;
    z.json("wiederherstellungen.json", restores::records(s, "", &[], 500).map(Value::Array))?;
    z.json("audit.json", audit(s))?;
    let samples = json!(*lock(&s.metrics));
    z.json("messwerte.json", Ok(samples))?;
    match job_logs(s, &mut z.1) {
        Ok(all) => all.iter().try_for_each(|(name, text)| z.add(name, text))?,
        Err(e) => z.add("vorgaenge/fehler.txt", &format!("{e:#}"))?,
    }
    agents(s, &mut z)?;
    z.0.finish()?;
    Ok(())
}

pub fn fetch(s: &App, _: &Req, u: &User) -> Reply {
    let name = format!("bastion-diagnose-{}-{}.zip", plain(&hostname()), local(now(), "%Y%m%d-%H%M"));
    s.db.audit(&u.name, "diagnose", &name);
    let s = s.clone();
    download(&name, None, "Diagnosedaten".into(), move |w| pack(&s, w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_secrets() {
        let mut v = json!({"path": "C:", "share_password": "x", "a": [{"Token": "y", "smtp_pass_set": "1", "code": "", "n": 3}], "vm": {"secret": {"z": 1}}});
        clean(&mut v);
        let e = "entfernt";
        assert_eq!(
            v,
            json!({"path": "C:", "share_password": e, "a": [{"Token": e, "smtp_pass_set": "1", "code": "", "n": 3}], "vm": {"secret": e}})
        );
        assert_eq!(plain("PC 1/ä:b"), "PC_1_ä_b");
    }
}
