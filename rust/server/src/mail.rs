//! Nachrichten per E-Mail.

use crate::auth::User;
use crate::http::{App, Code, Reply, Req, ok};
use crate::jobs::local;
use crate::machines::LAPTOPS;
use crate::state::Server;
use crate::tasks::background;
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{Message, SmtpTransport, Transport};
use std::time::Duration;

/// Name eines Auftrags in Nachrichten.
pub fn job_name(typ: &str) -> &str {
    match typ {
        "test_vm" => "VM-Starttest",
        "backup" => "Backup",
        "restore_files" => "Datei-Wiederherstellung",
        "restore_image" => "Image-Wiederherstellung",
        "restore_vm" => "VM-Wiederherstellung",
        "update" => "Agent-Update",
        "uninstall" => "Deinstallation",
        "storage_move" => "Backups verschieben",
        "storage_clean" => "Speicher bereinigen",
        "storage_check" => "Speicher prüfen",
        "verify" => "Restore-Prüfung",
        "export_file" => "Export",
        "import_file" => "Import",
        _ => typ,
    }
}

impl Server {
    /// Verschickt eine Nachricht, wenn ein Mailserver eingetragen ist.
    pub fn mail(&self, subject: &str, body: &str) -> Result<()> {
        let get = |key: &str| self.db.setting(key, "").trim().to_owned();
        let (host, to, user) = (get("smtp_host"), get("notify_to"), get("smtp_user"));
        if host.is_empty() || to.is_empty() {
            return Ok(());
        }
        let port = get("smtp_port").parse().unwrap_or(587);
        let from = Some(get("smtp_from")).filter(|f| !f.is_empty()).unwrap_or_else(|| format!("bastion@{host}"));
        let mut m = Message::builder().subject(subject).header(ContentType::TEXT_PLAIN);
        m = m.from(from.parse::<Mailbox>().with_context(|| format!("Absender {from}"))?);
        for a in to.split(',').map(str::trim).filter(|a| !a.is_empty()) {
            m = m.to(a.parse::<Mailbox>().with_context(|| format!("Empfänger {a}"))?);
        }
        let here = ["localhost", "127.0.0.1", "::1"].contains(&&*host);
        let tls = TlsParameters::new(host.clone())?;
        let tls = match port {
            465 => Tls::Wrapper(tls),
            // Ein Passwort geht nur verschlüsselt über das Netz
            _ if !user.is_empty() && !here => Tls::Required(tls),
            _ if here => Tls::None,
            _ => Tls::Opportunistic(tls),
        };
        let mut t = SmtpTransport::builder_dangerous(&host).port(port).tls(tls).timeout(Some(Duration::from_secs(30)));
        if !user.is_empty() {
            let pass = STANDARD.decode(get("smtp_pass")).ok().and_then(|b| self.unseal(&b).ok()).unwrap_or_default();
            t = t.credentials(Credentials::new(user, pass));
        }
        t.build().send(&m.body(body.to_owned())?)?;
        Ok(())
    }

    fn failure(&self, job: i64) -> Result<()> {
        let sql = "SELECT j.type,j.message,j.log,COALESCE(a.hostname,j.agent_id) FROM jobs j LEFT JOIN agents a ON a.id=j.agent_id
            WHERE j.id=? AND j.status='failed'";
        let row = self.db.row(sql, [job], |r| Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))?;
        let Some([typ, message, log, host]) = row else { return Ok(()) };
        let at = log.len().saturating_sub(4000);
        let at = (at..=log.len()).find(|i| log.is_char_boundary(*i)).unwrap_or(0);
        let log = if at > 0 { format!("...\n{}", &log[at..]) } else { log };
        let what = if host.is_empty() { job_name(&typ).to_owned() } else { format!("{} auf {host}", job_name(&typ)) };
        let url = self.public_url();
        let body = format!("{what} ist fehlgeschlagen (Auftrag {job}):\n\n{message}\n\nProtokoll:\n{log}\n\n{url}/#/jobs/{job}\n");
        self.mail(&format!("[Bastion] Fehler: {what}"), &body)
    }
}

/// Meldet Aufträge, die endgültig gescheitert sind. Andere überspringt es.
pub fn failed(s: &App, jobs: Vec<i64>) {
    if jobs.is_empty() || s.db.setting("notify_failure", "1") != "1" {
        return;
    }
    background(s, "E-Mail", move |s| jobs.iter().try_for_each(|j| s.failure(*j)));
}

/// Rechner, die zu lange nicht gesichert wurden, und Laptops, die zu lange
/// nicht verbunden waren.
pub fn stale(s: &App) -> Result<()> {
    let (limits, time) = (s.limits(), |t: i64| local(t, "%d.%m.%Y %H:%M"));
    let (mut subject, mut body) = (vec![], String::new());
    let sql = format!(
        "SELECT a.hostname,a.last_seen,COALESCE(MAX(sn.time),0) AS last FROM agents a LEFT JOIN snapshots sn ON sn.agent_id=a.id AND sn.deleted=0
        WHERE a.enrolled<?1 AND a.removed=0 AND a.imported=0 AND NOT (a.last_seen<?3 AND a.id IN {LAPTOPS})
        GROUP BY a.id HAVING last<CASE WHEN a.id IN {LAPTOPS} THEN ?2 ELSE ?1 END ORDER BY a.hostname"
    );
    let lines = s.db.rows(&sql, [limits.backup, limits.laptop_backup, limits.laptop_seen], |r| {
        let last: i64 = r.get(2)?;
        let when = if last > 0 { format!("zuletzt {}", time(last)) } else { "noch nie".into() };
        Ok(format!("- {}: {when} gesichert, zuletzt online {}", r.get::<_, String>(0)?, time(r.get(1)?)))
    })?;
    if limits.stale_days > 0 && !lines.is_empty() {
        subject.push(format!("{} Rechner ohne aktuelles Backup", lines.len()));
        body += &format!("Folgende Rechner haben kein aktuelles Backup:\n\n{}\n\n", lines.join("\n"));
    }
    let lost: Vec<_> = s.lost_laptops()?.iter().map(|(host, seen)| format!("- {host}: zuletzt online {}", time(*seen))).collect();
    if !lost.is_empty() {
        subject.push(format!("{} {} nicht verbunden", lost.len(), if lost.len() == 1 { "Laptop" } else { "Laptops" }));
        body += &format!("Folgende Laptops waren seit mehr als {} Tagen nicht verbunden:\n\n{}\n\n", limits.laptop_days, lost.join("\n"));
    }
    if subject.is_empty() {
        return Ok(());
    }
    s.mail(&format!("[Bastion] {}", subject.join(", ")), &format!("{body}{}\n", s.public_url()))
}

/// Neue Meldungen zu den Festplatten des Servers, jede nur einmal.
pub fn disks(s: &Server, all: &[String]) -> Result<()> {
    let known: Vec<String> = serde_json::from_str(&s.db.setting("disks_mailed", "[]")).unwrap_or_default();
    if known == all {
        return Ok(());
    }
    s.db.set_setting("disks_mailed", &serde_json::to_string(all)?)?;
    let new: Vec<_> = all.iter().filter(|p| !known.contains(p)).map(|p| format!("- {p}")).collect();
    if new.is_empty() || s.db.setting("notify_failure", "1") != "1" {
        return Ok(());
    }
    s.mail("[Bastion] Festplatte im Backup-Server", &format!("{}\n\n{}\n", new.join("\n"), s.public_url()))
}

pub fn test(s: &App, _: &Req, _: &User) -> Reply {
    s.mail("[Bastion] Test", "Die E-Mail-Benachrichtigung funktioniert.").code(400)?;
    ok()
}
