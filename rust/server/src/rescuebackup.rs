//! Sicherung aus dem Rettungssystem: Ein angemeldeter Benutzer sichert einen
//! Rechner, auf dem kein Agent läuft.

use crate::auth::{Right, User, agent_id, allowed, sha, token};
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json};
use crate::jobs::{BACKUP, BackupParams};
use crate::state::{Server, lock};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::model::nullable;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::atomic::Ordering::SeqCst;

/// So lange darf eine Sicherung höchstens dauern.
const TICKET: i64 = 7 * 86400;

#[derive(Deserialize)]
struct Machine {
    /// Vorhandenes System, leer: neuer Eintrag ohne Agent.
    #[serde(default)]
    agent_id: String,
    hostname: String,
    os: String,
    #[serde(default)]
    os_version: String,
    #[serde(default)]
    arch: String,
    #[serde(default, deserialize_with = "nullable")]
    macs: Vec<String>,
    #[serde(default)]
    layout: Value,
}

/// Legt den Auftrag an. Er läuft sofort: Wer ihn holt, steht schon fest.
pub fn begin(s: &App, r: &Req, u: &User) -> Reply {
    let m: Machine = r.json()?;
    if m.hostname.trim().is_empty() || m.hostname.len() > 255 || !["windows", "linux"].contains(&&*m.os) {
        return fail(400, "ungültige Anfrage");
    }
    let agent = system(s, &m).code(409)?;
    let _one = lock(&s.enqueue);
    if s.cleaning.load(SeqCst) {
        return fail(409, "Der Speicher wird gerade bereinigt. Bitte in ein paar Minuten noch einmal versuchen.");
    }
    let (job, params) = start(s, &agent, &u.name)
        .inspect_err(|_| {
            if m.agent_id.is_empty() {
                let _ = s.db.exec("DELETE FROM agents WHERE id=?", [&agent]);
            }
        })
        .code(409)?;
    let tok = token()?;
    let sql = "INSERT INTO restore_tokens(hash,job_id,snapshot_id,agent_id,expires) VALUES(?,?,'',?,?)";
    s.db.exec(sql, (sha(&tok), job, &agent, now() + TICKET))?;
    s.db.audit(&u.name, "rescue_backup", &format!("{} ({})", m.hostname, r.client_ip()));
    s.publish_job(job);
    json(&json!({"job_id": job, "agent_id": agent, "token": tok, "params": params}))
}

/// Zu welchem System die Sicherung gehört, entscheidet der Benutzer.
fn system(s: &Server, m: &Machine) -> Result<String> {
    if !m.agent_id.is_empty() {
        let sql = "SELECT id FROM agents WHERE id=? AND removed=0 AND proxy='' AND os=?";
        return s.db.get(sql, (&m.agent_id, &m.os))?.context("Dieses System gibt es nicht mehr");
    }
    let id = agent_id()?;
    // Das Geheimnis kennt niemand: Mit diesem Eintrag kann sich keiner anmelden
    let sql = "INSERT INTO agents(id,hostname,os,os_version,layout,arch,macs,secret_hash,enrolled,imported) VALUES(?,?,?,?,?,?,?,?,?,1)";
    let (layout, macs) = (m.layout.to_string(), json!(m.macs).to_string());
    s.db.exec(sql, params![id, m.hostname, m.os, m.os_version, layout, m.arch, macs, sha(&token()?), now()])?;
    s.publish("enrolled", &Value::Null);
    Ok(id)
}

fn start(s: &Server, agent: &str, by: &str) -> Result<(i64, Value)> {
    // Was ankommt, gehört zum laufenden Auftrag des Systems. Es darf nur einer sein.
    // Eine Wiederherstellung liest nur und bleibt nach einem Abbruch noch offen
    let sql = "SELECT COUNT(*) FROM jobs WHERE agent_id=? AND status='running' AND type<>'restore_image'";
    ensure!(s.db.count(sql, [agent])? == 0, "Für dieses System läuft gerade ein anderer Auftrag");
    if let Some(why) = s.backup_waits(0)? {
        bail!("Der Server kann gerade nicht sichern: {why}. Bitte später noch einmal versuchen");
    }
    let storage = s.default_storage()?;
    let wish = json!(BackupParams { kind: "image".into(), rescue: true, ..BackupParams::default() }).to_string();
    let params = s.prepare_backup(0, &wish, agent, storage)?;
    let sql = "INSERT INTO jobs(agent_id,plan_id,type,params,status,created,started,updated,created_by,storage_id,message)
        VALUES(?,0,?,?,'running',?,?,?,?,?,'Rettungssystem')";
    let t = now();
    let job = s.db.insert(sql, params![agent, BACKUP, params, t, t, t, by, storage])?;
    s.set_agent_store(agent, storage);
    Ok((job, serde_json::from_str(&params)?))
}

/// Darf sich dieser Benutzer dafür am Rettungssystem anmelden?
pub fn may(role: &str) -> bool {
    allowed(role, Right::Operator)
}
