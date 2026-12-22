//! Kopien von Rechnern: eigene Identität und der erste Start nach einer
//! Wiederherstellung.

use crate::agents::Info;
use crate::auth::{Principal, agent_id, sha, token};
use crate::db::now;
use crate::http::{App, Fail, Reply, Req, fail, json};
use crate::jobs::{ONLINE, RESTORE_VM, parse_mac};
use crate::machines::CLONE_UPDATER;
use crate::plans::list;
use crate::restores::{hardware_line, records};
use crate::state::{Server, lock};
use crate::vmrestore::check_mode;
use anyhow::{Context, Result, ensure};
use axum::response::Response;
use bastion_core::model::Snapshot;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashSet;

/// So lange nach der letzten Meldung gilt das Original als laufend.
pub const CLONE_WINDOW: i64 = 600;
const MAX_CLONES: i64 = 100;

pub fn known(s: &str) -> &str {
    if s.is_empty() { "unbekannt" } else { s }
}

/// Eine Identität gehört zu einem Rechner. Meldet sich damit ein zweiter,
/// während der erste läuft, ist er ein Klon und bekommt eine eigene. Ist der
/// erste still, ist der Rechner auf andere Hardware umgezogen.
pub fn check_machine(s: &Server, agent: &str, i: &Info) -> Result<Option<Response>, Fail> {
    let _one = lock(&s.machines);
    let sql = "SELECT COALESCE(machine_id,''),COALESCE(macs,'[]'),last_seen,hostname,COALESCE(hardware,'') FROM agents WHERE id=?";
    let row = s.db.row(sql, [agent], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
    })?;
    let Some((machine, macs, seen, host, hw)) = row else { return Ok(None) };
    if i.machine_id.is_empty() {
        let old = !machine.is_empty() && now() - seen < ONLINE && disjoint(&list(&macs), &i.macs);
        return if old { answer_old_clone(s, agent, &host, i).map(Some) } else { Ok(None) };
    }
    if machine == i.machine_id {
        first_boot(s, agent, agent, i, false)?;
        return Ok(None);
    }
    if !machine.is_empty() && now() - seen < CLONE_WINDOW {
        let (id, reply) = split_clone(s, agent, &host, i)?;
        first_boot(s, agent, &id, i, true)?;
        return Ok(Some(reply));
    }
    s.db.exec("UPDATE agents SET machine_id=? WHERE id=?", (&i.machine_id, agent))?;
    if !machine.is_empty() {
        let (old, new) = (serde_json::from_str(&hw).unwrap_or_default(), i.hardware.clone().unwrap_or_default());
        let detail =
            format!("{host} ({agent}) läuft jetzt auf anderer Hardware: {} → {}", known(&hardware_line(&old)), known(&hardware_line(&new)));
        s.db.audit("-", "hardware_changed", &detail);
    }
    first_boot(s, agent, agent, i, !machine.is_empty())?;
    Ok(None)
}

/// Beide Listen bekannt und keine Netzwerkkarte gemeinsam.
fn disjoint(a: &[String], b: &[String]) -> bool {
    let macs = |l: &[String]| l.iter().filter_map(|m| parse_mac(m)).collect::<HashSet<_>>();
    let (a, b) = (macs(a), macs(b));
    !a.is_empty() && !b.is_empty() && a.is_disjoint(&b)
}

fn split_clone(s: &Server, original: &str, host: &str, i: &Info) -> Result<(String, Response), Fail> {
    let secret = token()?;
    let found: Option<String> =
        s.db.get("SELECT id FROM agents WHERE clone_of=? AND machine_id=? AND removed=0", [original, &i.machine_id])?;
    let id = if let Some(id) = found {
        // Der Agent konnte sie nicht speichern und fragt noch einmal
        s.db.exec("UPDATE agents SET secret_hash=? WHERE id=?", (sha(&secret), &id))?;
        id
    } else {
        if s.db.count("SELECT COUNT(*) FROM agents WHERE clone_of=? AND enrolled>?", (original, now() - 86400))? >= MAX_CLONES {
            return fail(429, format!("zu viele Klone von {host} an einem Tag, Agent auf diesem Rechner neu installieren"));
        }
        let id = agent_id()?;
        let hw = i.hardware.as_ref().map(Value::to_string).unwrap_or_default();
        s.db.exec(
            "INSERT INTO agents(id,hostname,os,os_version,arch,version,ips,macs,secret_hash,enrolled,last_seen,machine_id,clone_of,hardware)
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                id,
                i.hostname,
                i.os,
                i.os_version,
                i.arch,
                i.version,
                json!(i.ips).to_string(),
                json!(i.macs).to_string(),
                sha(&secret),
                now(),
                now(),
                i.machine_id,
                original,
                hw
            ],
        )?;
        let detail = format!(
            "{} ({}) meldete sich mit der Identität von {host} ({original}), das gleichzeitig läuft – als eigener Agent {id} angemeldet. Hardware: {}",
            i.hostname,
            i.ips.first().map_or("?", |x| x),
            known(&hardware_line(i.hardware.as_ref().unwrap_or(&Value::Null)))
        );
        s.db.audit("-", "agent_clone", &detail);
        s.publish("enrolled", &Value::Null);
        id
    };
    let reason = format!("Anderer Rechner mit der Agent-Identität von {host} erkannt");
    let job = json!({"id": 0, "type": "identity", "params": {"agent_id": id, "secret": secret, "clone_of": original, "reason": reason}});
    Ok((id, json(&job)?))
}

/// Ein älterer Agent nennt keine Hardware. Er bekommt erst ein Update.
fn answer_old_clone(s: &Server, original: &str, host: &str, i: &Info) -> Reply {
    let last = s.db.count("SELECT COALESCE(clone_seen,0) FROM agents WHERE id=?", [original])?;
    let info = json!({"hostname": i.hostname, "ips": i.ips, "macs": i.macs, "version": i.version});
    s.db.exec("UPDATE agents SET clone_seen=?,clone_info=? WHERE id=?", (now(), info.to_string(), original))?;
    if now() - last > 3600 {
        let ip = i.ips.first().map_or("?", |x| x);
        let detail = format!(
            "Zweiter Rechner ({ip}, andere Netzwerkkarten, Agent {}) mit der Identität von {host} ({original}) – erhält keine Aufträge",
            i.version
        );
        s.db.audit("-", "agent_clone", &detail);
    }
    let Some(b) = s.update_for(&i.os, &i.arch, &i.version) else {
        return fail(409, format!("Klon von {host} erkannt: dieser Rechner erhält keine Aufträge. Agent neu installieren."));
    };
    let params = b.update_params();
    let sql =
        "INSERT INTO jobs(agent_id,type,status,params,created,started,updated,created_by,message) VALUES(?,'update','running',?,?,?,?,?,?)";
    let id = s.db.insert(
        sql,
        params![original, params.to_string(), now(), now(), now(), CLONE_UPDATER, "Update für einen Klon (danach eigene Identität)"],
    )?;
    s.publish_job(id);
    json(&json!({"id": id, "type": "update", "params": params}))
}

// ---------- Erster Start ----------

/// Ergänzt das Protokoll einer Wiederherstellung um das, was das neue System
/// beim ersten Start meldet. Den Auftrag nennt eine Notiz des Rettungssystems.
/// Ältere hinterlassen keine, dann zählt mit `guess` die letzte
/// Wiederherstellung dieses Rechners aus sieben Tagen.
fn first_boot(s: &Server, original: &str, agent: &str, i: &Info, guess: bool) -> Result<()> {
    const DONE: &str = "FROM jobs j JOIN snapshots s ON s.id=COALESCE(NULLIF(j.snapshot_id,''),json_extract(j.params,'$.snapshot_id'))
        WHERE j.type IN ('restore_image','restore_vm') AND j.status='success'";
    let noted = i.restored.as_ref().and_then(|r| r["job_id"].as_i64());
    let job: Option<i64> = match noted {
        // Nach der Trennung meldet sich der Klon unter seiner eigenen Nummer
        Some(job) => {
            let sql = format!(
                "SELECT j.id {DONE} AND j.id=?1 AND (s.agent_id=?2 OR s.agent_id=(SELECT NULLIF(clone_of,'') FROM agents WHERE id=?2))"
            );
            s.db.get(&sql, (job, original))?
        }
        None if guess => {
            let sql = format!(
                "SELECT j.id {DONE} AND s.agent_id=? AND j.finished>?
                 AND j.id NOT IN (SELECT job_id FROM restores WHERE report LIKE '%\"first_boot\"%') ORDER BY j.finished DESC LIMIT 1"
            );
            s.db.get(&sql, (original, now() - 7 * 86400))?
        }
        None => None,
    };
    let Some(job) = job else { return Ok(()) };
    let record = || Ok::<_, anyhow::Error>(records(s, "WHERE job_id=?", &[&job], 1)?.pop());
    let found = match record()? {
        Some(r) => Some(r),
        None => {
            let row =
                s.db.row("SELECT type,message FROM jobs WHERE id=?", [job], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let (typ, message) = row.unwrap_or_default();
            s.record_restore(job, &typ, &json!({"success": true, "message": message}))?;
            record()?
        }
    };
    let Some(mut report) = found.map(|mut r| r["report"].take()).filter(|r| r.is_object() && r["first_boot"].is_null()) else {
        return Ok(());
    };
    let guessed = noted.is_none();
    let mut boot = json!({"time": now(), "agent_id": agent, "hostname": i.hostname, "software": format!("Bastion-Agent {}", i.version),
        "environment": i.os_version});
    if let Some(h) = &i.hardware {
        boot["hardware"] = h.clone();
        if report["hardware"].is_null() {
            report["hardware"] = h.clone();
        }
    }
    if guessed {
        boot["guessed"] = json!(true);
    }
    report["first_boot"] = boot;
    s.db.exec("UPDATE restores SET report=? WHERE job_id=?", (report.to_string(), job))?;
    let note = if guessed { " (zugeordnet, weil der Rechner kurz nach der Wiederherstellung auf anderer Hardware auftauchte)" } else { "" };
    let hardware = hardware_line(i.hardware.as_ref().unwrap_or(&Value::Null));
    s.db.audit("-", "restore_first_boot", &format!("Auftrag {job}: wiederhergestelltes System gestartet auf {}{note}", known(&hardware)));

    // Eine ältere Sicherung bringt ihren älteren Agent mit zurück
    let auto = s.db.setting("auto_update_agents", "") == "1" && !i.version.is_empty();
    if auto && s.update_for(&i.os, &i.arch, &i.version).is_some() {
        let sql = "SELECT COUNT(*) FROM jobs WHERE agent_id=? AND type='update' AND status IN ('queued','running')";
        if s.db.count(sql, [agent])? == 0 {
            s.queue_update(agent, "Erster Start")?;
        }
    }
    Ok(())
}

// ---------- Identität eines wiederhergestellten Systems ----------

/// Gibt dem System in einer neuen VM eine eigene Identität. Danach fragt das
/// Rettungssystem darin, bevor es das Abbild schreibt. Wer noch einmal fragt,
/// bekommt für denselben Agent ein neues Geheimnis.
pub fn identity(s: &App, r: &Req, p: &Principal) -> Reply {
    let job = r.id();
    let Some(x) = p.restore.as_ref().filter(|x| x.guest && x.job == job) else {
        return fail(403, "nur für das Rettungssystem dieser Wiederherstellung");
    };
    let sql = "SELECT type,COALESCE(json_extract(j.params,'$.restore_mode'),''),COALESCE(json_extract(j.params,'$.name'),''),COALESCE(a.hostname,''),
        j.status='running' AND j.cancel=0 FROM jobs j LEFT JOIN agents a ON a.id=j.agent_id WHERE j.id=?";
    let row = s.db.row(sql, [job], |r| Ok(([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?], r.get::<_, bool>(4)?)))?;
    let Some(([typ, mode, vm, host], active)) = row else { return fail(409, "Wiederherstellung nicht aktiv") };
    if typ != RESTORE_VM {
        // Die VM eines Starttests hat kein Netz und wird danach gelöscht
        return fail(409, "keine Wiederherstellung als VM");
    }
    if !active {
        return fail(409, "Wiederherstellung nicht aktiv");
    }
    let Some(snap) = s.snapshot(&x.snapshot)? else { return fail(404, "Backup nicht gefunden") };
    match &*mode {
        // Bei leerer Antwort löscht das Rettungssystem die alte Identität
        "test" => return json(&json!({"agent_id": "", "secret": "", "clone_of": "", "reason": ""})),
        "replace" => return replacement(s, job, &snap),
        "" | "new" => {}
        _ => return fail(409, "Unbekannter Modus"),
    }
    let sql = "SELECT hostname,COALESCE(os,''),COALESCE(arch,'') FROM agents WHERE id=?";
    let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?));
    let (known_host, known_os, arch) = s.db.row(sql, [&snap.agent_id], row)?.unwrap_or_default();
    let name = if snap.hostname.is_empty() { known_host } else { snap.hostname };
    let os = if known_os.is_empty() { snap.os } else { known_os };
    let secret = token()?;
    let _one = lock(&s.machines);
    let found: Option<String> = s.db.get("SELECT id FROM agents WHERE restore_job=? AND removed=0", [job])?;
    let id = if let Some(id) = found {
        s.db.exec("UPDATE agents SET secret_hash=? WHERE id=?", (sha(&secret), &id))?;
        id
    } else {
        let id = agent_id()?;
        let sql = "INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,clone_of,restore_job) VALUES(?,?,?,?,?,?,?,?)";
        s.db.exec(sql, params![id, name, os, arch, sha(&secret), now(), snap.agent_id, job])?;
        let detail = format!(
            "Auftrag {job}: VM {} auf {} aus dem Backup von {} ({}) wird als eigener Agent {id} angemeldet",
            known(&vm),
            known(&host),
            known(&name),
            snap.agent_id
        );
        s.db.audit("-", "agent_clone", &detail);
        s.publish("enrolled", &Value::Null);
        id
    };
    json(
        &json!({"agent_id": id, "secret": secret, "clone_of": snap.agent_id, "reason": format!("Wiederherstellung als VM (Auftrag {job})")}),
    )
}

/// Bereitet die Übernahme der Identität vor. Das Original meldet sich weiter
/// mit seinem Geheimnis, bis das neue System nach dem Auftrag erscheint.
fn replacement(s: &Server, job: i64, snap: &Snapshot) -> Reply {
    let _one = lock(&s.machines);
    if snap.kind != "image" || check_mode(s, snap, "replace", "", false).is_err() {
        return fail(409, "Original nicht für die Übernahme verfügbar");
    }
    let secret = token()?;
    let sql = "INSERT INTO replacement_agents(agent_id,job_id,previous_hash,next_hash,seen,expires)
        SELECT a.id,j.id,a.secret_hash,?1,a.last_seen,?2 FROM agents a JOIN jobs j ON j.id=?3
        WHERE a.id=?4 AND a.removed=0 AND a.last_seen<=?5 AND j.type='restore_vm' AND j.cancel=0 AND j.status='running'
        AND json_extract(j.params,'$.snapshot_id')=?6 AND json_extract(j.params,'$.restore_mode')='replace'
        ON CONFLICT(agent_id) DO UPDATE SET job_id=excluded.job_id,previous_hash=excluded.previous_hash,
        next_hash=excluded.next_hash,seen=excluded.seen,expires=excluded.expires
        WHERE replacement_agents.job_id=excluded.job_id OR replacement_agents.expires<=?7
        OR NOT EXISTS (SELECT 1 FROM jobs WHERE id=replacement_agents.job_id AND status IN ('running','success') AND cancel=0)";
    let values = params![sha(&secret), now() + 7 * 86400, job, snap.agent_id, now() - CLONE_WINDOW, snap.id, now()];
    if s.db.exec(sql, values)? != 1 {
        return fail(409, "Übernahme nicht verfügbar");
    }
    json(&json!({"agent_id": snap.agent_id, "secret": secret, "clone_of": "", "reason": ""}))
}

/// Ohne vorbereitete Identität darf der Host das neue System nicht starten.
pub fn check_identity(s: &Server, job: i64) -> Result<()> {
    let sql = "SELECT COALESCE(json_extract(j.params,'$.restore_mode'),''),COALESCE(json_extract(s.data,'$.imported'),'')<>''
        FROM jobs j LEFT JOIN snapshots s ON s.id=json_extract(j.params,'$.snapshot_id') WHERE j.id=?";
    let row = s.db.row(sql, [job], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?;
    let (mode, imported) = row.context("Wiederherstellungsmodus nicht lesbar")?;
    let ready = match &*mode {
        "replace" => {
            let sql = "SELECT COUNT(*) FROM replacement_agents r JOIN agents a ON a.id=r.agent_id WHERE r.job_id=? AND r.expires>?
                AND a.removed=0 AND a.secret_hash=r.previous_hash AND a.last_seen=r.seen";
            s.db.count(sql, (job, now()))?
        }
        "new" if !imported => s.db.count("SELECT COUNT(*) FROM agents WHERE restore_job=? AND removed=0", [job])?,
        _ => 1,
    };
    ensure!(ready == 1, "Agent-ID nicht vorbereitet. Originalstatus, Agent im Backup und Rettungsmedium prüfen");
    Ok(())
}

/// Nur die erste Meldung des neuen Systems löst die Übernahme ein. Hat sich
/// das Original seit der Vorbereitung gemeldet, gilt sie nicht mehr.
pub fn take_over(s: &Server, agent: &str, hash: &str) -> Result<bool> {
    let _one = lock(&s.machines);
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    let sql = "UPDATE agents SET secret_hash=?1,machine_id='',macs='[]',clone_seen=0
        WHERE id=?2 AND removed=0 AND imported=0 AND proxy='' AND last_seen<=?3
        AND EXISTS (SELECT 1 FROM replacement_agents r JOIN jobs j ON j.id=r.job_id
        WHERE r.agent_id=agents.id AND r.previous_hash=agents.secret_hash AND r.next_hash=?1 AND r.seen=agents.last_seen
        AND r.expires>?4 AND j.type='restore_vm' AND j.status='success' AND j.cancel=0 AND json_extract(j.params,'$.restore_mode')='replace')";
    if tx.execute(sql, (hash, agent, now() - CLONE_WINDOW, now()))? != 1 {
        return Ok(false);
    }
    tx.execute("DELETE FROM replacement_agents WHERE agent_id=?", [agent])?;
    tx.commit()?;
    drop(c);
    s.db.audit("-", "agent_replaced", &format!("Agent-ID übernommen: {agent}"));
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_cards() {
        let l = |m: &[&str]| m.iter().map(|m| (*m).to_owned()).collect::<Vec<_>>();
        let (a, b) = (l(&["00:11:22:33:44:55", "00:11:22:33:44:66"]), l(&["00-11-22-33-44-66"]));
        assert!(!disjoint(&a, &b));
        assert!(disjoint(&a, &l(&["00:11:22:33:44:77"])));
        assert!(!disjoint(&a, &[]) && !disjoint(&a, &l(&["Unsinn"])));
    }
}
