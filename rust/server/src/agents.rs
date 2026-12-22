//! Schnittstelle für die Agents, gleich mit dem Go-Server.

use crate::auth::{Principal, agent_id, sha, token};
use crate::db::now;
use crate::http::{App, Code, Fail, Reply, Req, blocking, empty, fail, json, ok, read_body, split};
use crate::jobs::{BACKUP, BackupParams, ONLINE, connection_failure, is_restore, parse_mac, space, space_verdict, storage_full};
use crate::machines::CLONE_UPDATER;
use crate::plans::list;
use crate::restores::hardware_line;
use crate::state::{Server, lock};
use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use bastion_core::model::{Id, Snapshot, nullable};
use bastion_core::store::{Missing, Store, write_durable};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Component, Path};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::time::Instant;

// ---------- Anmelden und abmelden ----------

#[derive(Deserialize)]
struct Enroll {
    token: String,
    hostname: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    arch: String,
    #[serde(default)]
    version: String,
    #[serde(default, deserialize_with = "nullable")]
    ips: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    macs: Vec<String>,
}

pub fn enroll(s: &App, r: &Req, (): &()) -> Reply {
    let e: Enroll = r.json()?;
    if e.token.is_empty() || e.hostname.is_empty() {
        return fail(400, "ungültige Anfrage");
    }
    if !s.login.allow(&format!("enroll:{}", r.client_ip())) {
        return fail(429, "zu viele Versuche");
    }
    let hash = sha(&e.token);
    let refused = || fail(403, "Anmelde-Token ungültig oder abgelaufen");
    let sql = "SELECT COALESCE(grp,''),plan_id,uses FROM tokens WHERE hash=? AND (expires=0 OR expires>=?) AND uses<>0";
    let row = s.db.row(sql, (&hash, now()), |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
    let Some((group, plan, uses)) = row else {
        s.db.audit("-", "enroll_rejected", &format!("{} {}", e.hostname, r.client_ip()));
        return refused();
    };
    // in einem Schritt, damit gleichzeitige Anmeldungen die Grenze einhalten
    if uses > 0 && s.db.exec("UPDATE tokens SET uses=uses-1 WHERE hash=? AND uses>0", [&hash])? == 0 {
        return refused();
    }
    // Jede Anmeldung bekommt eine neue Identität. Name und Netzwerkkarte sind
    // kein Beweis, deshalb übernimmt niemand von selbst fremde Sicherungen.
    let replaces = previous_agent(s, &e.hostname, &e.macs)?;
    let (id, secret) = (agent_id()?, token()?);
    s.db.exec(
        "INSERT INTO agents(id,hostname,os,arch,version,ips,macs,secret_hash,grp,enrolled,last_seen,replaces) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
        params![id, e.hostname, e.os, e.arch, e.version, json!(e.ips).to_string(), json!(e.macs).to_string(), sha(&secret), group, now(), now(), replaces],
    )?;
    if plan > 0 {
        s.db.exec("INSERT OR IGNORE INTO plan_targets(plan_id,target) VALUES(?,?)", (plan, format!("agent:{id}")))?;
    }
    s.db.exec("UPDATE rollouts SET status='done',message='Agent angemeldet',agent_id=?,updated=? WHERE token_hash=?", (&id, now(), &hash))?;
    let mut detail = format!("{} ({}) als {id}", e.hostname, r.client_ip());
    if !replaces.is_empty() {
        detail += &format!(" – vermutlich Neuinstallation von {replaces}, Übernahme durch Administrator nötig");
    }
    s.db.audit("-", "enroll", &detail);
    s.publish("enrolled", &Value::Null);
    json(&json!({"agent_id": id, "secret": secret, "signing_key": s.signing_key()}))
}

/// Früherer Agent mit demselben Namen und einer gleichen Netzwerkkarte.
fn previous_agent(s: &Server, host: &str, macs: &[String]) -> Result<String> {
    let want: Vec<_> = macs.iter().filter_map(|m| parse_mac(m)).collect();
    let sql = "SELECT id,COALESCE(macs,'[]'),imported FROM agents WHERE lower(hostname)=lower(?) ORDER BY enrolled DESC";
    let all = s.db.rows(sql, [host], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)))?;
    let fits = |macs: &str| list(macs).iter().filter_map(|m| parse_mac(m)).any(|m| want.contains(&m));
    Ok(all.into_iter().find(|(_, macs, imported)| *imported || fits(macs)).map(|a| a.0).unwrap_or_default())
}

/// Ein Agent wird deinstalliert. Seine Sicherungen bleiben.
pub fn goodbye(s: &App, r: &Req, p: &Principal) -> Reply {
    let req: Value = r.json().unwrap_or_default();
    let host: String = s.db.get("SELECT hostname FROM agents WHERE id=?", [&p.agent])?.unwrap_or_default();
    s.db.exec("UPDATE agents SET removed=?,secret_hash='' WHERE id=?", (now(), &p.agent))?;
    let sql =
        "UPDATE jobs SET status='canceled',message='Agent deinstalliert',finished=? WHERE agent_id=? AND status IN ('queued','waiting')";
    s.db.exec(sql, (now(), &p.agent))?;
    s.db.audit("-", "agent_removed", &format!("{host} ({}): {}", p.agent, req["reason"].as_str().unwrap_or("")));
    s.publish("agent", &json!({"id": p.agent, "online": false, "removed": true}));
    ok()
}

// ---------- Aufträge abholen ----------

/// Was ein Agent bei jeder Abfrage über seinen Rechner sagt.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Info {
    hostname: String,
    os: String,
    os_version: String,
    arch: String,
    version: String,
    #[serde(deserialize_with = "nullable")]
    ips: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    macs: Vec<String>,
    layout: Option<Value>,
    machine_id: String,
    hardware: Option<Value>,
    running_job: i64,
    lists: bool,
    vms: Option<Vec<Value>>,
    vm_target: Option<Value>,
}

pub async fn poll(State(s): State<App>, req: Request) -> Result<Response, Fail> {
    let (mut req, body) = split(&s, req).await?;
    let s1 = s.clone();
    let (p, mut req) = {
        let auth = move || {
            let p = s1.agent_only(&req)?;
            Ok((p, std::mem::take(&mut req)))
        };
        blocking(auth).await?
    };
    read_body(&mut req, body, 4 << 20).await?;
    let s1 = s.clone();
    let agent = p.agent.clone();
    if let Some(r) = blocking(move || arrived(&s1, &p.agent, &req.json()?)).await? {
        return Ok(r);
    }
    let waiter = s.waiter(&agent);
    let end = Instant::now() + Duration::from_secs(25);
    loop {
        let (s1, a) = (s.clone(), agent.clone());
        let next = move || {
            if let Some(l) = lock(&s1.lists).next(&a) {
                return Ok(Some(json!({"id": 0, "type": "", "params": null, "list": l})));
            }
            Ok(s1.dispatch(&a)?)
        };
        if let Some(job) = blocking(next).await? {
            return json(&job);
        }
        if Instant::now() >= end || s.stopping() {
            blocking(move || Ok(s.db.exec("UPDATE agents SET last_seen=? WHERE id=?", (now(), agent))?)).await?;
            return empty();
        }
        let _ = tokio::time::timeout_at(end.min(Instant::now() + Duration::from_secs(5)), waiter.notified()).await;
    }
}

/// Hält fest, was der Agent meldet. Eine Antwort gibt es nur für einen Klon.
fn arrived(s: &Server, agent: &str, i: &Info) -> Result<Option<Response>, Fail> {
    // Ein Klon darf weder die Angaben des Originals ändern noch seine Aufträge holen
    if let Some(r) = check_machine(s, agent, i)? {
        return Ok(Some(r));
    }
    let seen = s.db.count("SELECT last_seen FROM agents WHERE id=?", [agent])?;
    if now() - seen >= ONLINE {
        s.publish("agent", &json!({"id": agent, "online": true}));
    }
    let text = |v: &Option<Value>| v.as_ref().map(Value::to_string);
    s.db.exec(
        "UPDATE agents SET hostname=?,os=?,os_version=?,arch=?,version=?,ips=?,macs=?,last_seen=?,layout=COALESCE(?,layout),
         vm_target=COALESCE(?,vm_target),hardware=COALESCE(?,hardware) WHERE id=?",
        params![
            i.hostname,
            i.os,
            i.os_version,
            i.arch,
            i.version,
            json!(i.ips).to_string(),
            json!(i.macs).to_string(),
            now(),
            text(&i.layout),
            text(&i.vm_target),
            text(&i.hardware),
            agent
        ],
    )?;
    if let Some(vms) = &i.vms {
        crate::machines::save_vms(s, agent, vms)?;
    }
    s.close_forgotten(agent, i.running_job)?;
    lock(&s.lists).set_able(agent, i.lists);
    Ok(None)
}

// ---------- Klone ----------

/// So lange nach der letzten Meldung gilt das Original als laufend.
const CLONE_WINDOW: i64 = 600;
const MAX_CLONES: i64 = 100;

fn known(s: &str) -> &str {
    if s.is_empty() { "unbekannt" } else { s }
}

/// Eine Identität gehört zu einem Rechner. Meldet sich damit ein zweiter,
/// während der erste läuft, ist er ein Klon und bekommt eine eigene. Ist der
/// erste still, ist der Rechner auf andere Hardware umgezogen.
fn check_machine(s: &Server, agent: &str, i: &Info) -> Result<Option<Response>, Fail> {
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
        return Ok(None);
    }
    if !machine.is_empty() && now() - seen < CLONE_WINDOW {
        return split_clone(s, agent, &host, i).map(Some);
    }
    s.db.exec("UPDATE agents SET machine_id=? WHERE id=?", (&i.machine_id, agent))?;
    if !machine.is_empty() {
        let (old, new) = (serde_json::from_str(&hw).unwrap_or_default(), i.hardware.clone().unwrap_or_default());
        let detail =
            format!("{host} ({agent}) läuft jetzt auf anderer Hardware: {} → {}", known(&hardware_line(&old)), known(&hardware_line(&new)));
        s.db.audit("-", "hardware_changed", &detail);
    }
    Ok(None)
}

/// Beide Listen bekannt und keine Netzwerkkarte gemeinsam.
fn disjoint(a: &[String], b: &[String]) -> bool {
    let macs = |l: &[String]| l.iter().filter_map(|m| parse_mac(m)).collect::<HashSet<_>>();
    let (a, b) = (macs(a), macs(b));
    !a.is_empty() && !b.is_empty() && a.is_disjoint(&b)
}

fn split_clone(s: &Server, original: &str, host: &str, i: &Info) -> Reply {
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
    json(&json!({"id": 0, "type": "identity", "params": {"agent_id": id, "secret": secret, "clone_of": original, "reason": reason}}))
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

// ---------- Meldungen zu einem Auftrag ----------

struct Job {
    id: i64,
    status: String,
    typ: String,
}

/// Der Auftrag aus der Adresse, wenn der Absender darüber berichten darf.
fn job(s: &Server, r: &Req, p: &Principal) -> Result<Job, Fail> {
    let id = r.id();
    let sql = "SELECT COALESCE(agent_id,''),status,type FROM jobs WHERE id=?";
    let Some((agent, status, typ)) = s.db.row(sql, [id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))? else {
        return fail(403, "Auftrag unbekannt");
    };
    match &p.restore {
        Some(x) if x.job != id => fail(403, "Token gilt nicht für diesen Auftrag"),
        None if agent != p.agent => fail(403, "Auftrag gehört zu einem anderen Agent"),
        _ => Ok(Job { id, status, typ }),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Progress {
    percent: f64,
    files: i64,
    bytes: i64,
    total: i64,
    message: String,
    #[serde(deserialize_with = "nullable")]
    log: Vec<String>,
}

pub fn progress(s: &App, r: &Req, p: &Principal) -> Reply {
    let j = job(s, r, p)?;
    let x: Progress = r.json()?;
    if j.status == "failed" || j.status == "canceled" {
        // Der Server hat den Auftrag schon beendet: Der Agent soll aufhören
        return json(&json!({"cancel": true}));
    }
    s.db.exec("UPDATE jobs SET status='running' WHERE id=? AND status='waiting'", [j.id])?;
    let sql = "UPDATE jobs SET percent=?,message=?,files=?,bytes=?,total=?,updated=? WHERE id=?";
    s.db.exec(sql, (x.percent, x.message, x.files, x.bytes, x.total, now(), j.id))?;
    s.append_log(j.id, &x.log)?;
    s.speeds.track(j.id, x.bytes);
    s.publish_job(j.id);
    let mut reply = json!({"cancel": s.db.count("SELECT cancel FROM jobs WHERE id=?", [j.id])? != 0});
    if p.restore.is_none() {
        // Während eines Auftrags fragt der Agent nicht nach neuen
        s.db.exec("UPDATE agents SET last_seen=? WHERE id=?", (now(), &p.agent))?;
        if let Some(l) = lock(&s.lists).next(&p.agent) {
            reply["list"] = l;
        }
    }
    json(&reply)
}

pub fn result(s: &App, r: &Req, p: &Principal) -> Reply {
    let j = job(s, r, p)?;
    let res: Value = r.json()?;
    let ignored = || json(&json!({"ok": "ignored"}));
    if !["running", "waiting", "queued"].contains(&&*j.status) {
        return ignored();
    }
    let flag = |k: &str| res[k].as_bool().unwrap_or(false);
    let mut message = res["message"].as_str().unwrap_or("");
    let canceled = s.db.count("SELECT cancel FROM jobs WHERE id=?", [j.id])? != 0;
    let mut status = match (flag("success"), flag("waiting")) {
        (true, true) => "waiting",
        (true, false) => "success",
        _ if canceled => "canceled",
        _ => "failed",
    };
    let sql = if j.typ == BACKUP { "SELECT id FROM snapshots WHERE job_id=?" } else { "SELECT snapshot_id FROM jobs WHERE id=?" };
    let snapshot: String = s.db.get(sql, [j.id])?.unwrap_or_default();
    if j.typ == BACKUP && status == "success" && snapshot.is_empty() {
        (status, message) = ("failed", "Backup meldet Erfolg, aber es wurde kein Backup gespeichert");
    }
    let finished = if status == "waiting" { 0 } else { now() };
    let sql = "UPDATE jobs SET status=?1,message=?2,snapshot_id=?3,finished=?4,percent=CASE WHEN ?1='success' THEN 100 ELSE percent END
        WHERE id=?5 AND status IN ('running','waiting','queued')";
    if s.db.exec(sql, (status, message, &snapshot, finished, j.id))? == 0 {
        return ignored();
    }
    let log = res["log"].as_array().map_or(&[][..], |l| l).iter().filter_map(Value::as_str);
    s.append_log(j.id, &log.map(str::to_owned).collect::<Vec<_>>())?;
    if j.typ == BACKUP && status == "failed" && snapshot.is_empty() && connection_failure(message) {
        s.retry_after_disconnect(j.id);
    }
    if status != "waiting" && j.typ == "restore_image" {
        s.db.exec("DELETE FROM restore_tokens WHERE job_id=?", [j.id])?;
    }
    if status == "success" && is_restore(&j.typ) {
        s.record_restore(j.id, &j.typ, &res)?;
    }
    s.speeds.forget(j.id);
    s.publish_job(j.id);
    if status == "success" && j.typ == BACKUP {
        s.apply_retention(&snapshot)?;
    }
    ok()
}

/// Das Rettungssystem hat sich nicht gemeldet.
pub fn stale(s: &App, r: &Req, p: &Principal) -> Reply {
    let j = job(s, r, p)?;
    if j.status == "waiting" {
        let res: Value = r.json().unwrap_or_default();
        let message = res["message"].as_str().unwrap_or("");
        s.db.exec("UPDATE jobs SET status='failed',message=?,finished=? WHERE id=?", (message, now(), j.id))?;
        s.db.exec("DELETE FROM restore_tokens WHERE job_id=?", [j.id])?;
        s.publish_job(j.id);
    }
    ok()
}

/// Fragt, ob der Platz reicht, bevor der Agent Daten liest.
pub fn space_check(s: &App, r: &Req, p: &Principal) -> Reply {
    #[derive(Deserialize)]
    struct Need {
        need: i64,
        #[serde(default)]
        full: bool,
    }
    let j = job(s, r, p)?;
    let n: Need = r.json()?;
    if n.need < 0 || j.status != "running" {
        return fail(400, "ungültige Anfrage");
    }
    let (st, _) = store(s, p)?;
    json(&space(st.dir()).map_or(json!({}), |(free, reserve)| space_verdict(free, reserve, n.need, n.full)))
}

// ---------- Datenblöcke ----------

fn store(s: &Server, p: &Principal) -> Result<(Arc<Store>, i64), Fail> {
    s.store_for(p).context("Speicherort nicht verfügbar").code(503)
}

/// Nach Blöcken fragen und welche schicken darf nur, wer gerade sichert.
/// Sonst könnte ein Rechner den Speicher füllen oder herausfinden, was andere
/// gespeichert haben.
fn backing_up(s: &Server, p: &Principal) -> Result<(), Fail> {
    let sql = "SELECT EXISTS (SELECT 1 FROM jobs WHERE agent_id=? AND type='backup' AND status='running')";
    if s.db.count(sql, [&p.agent])? == 0 {
        return fail(409, "kein laufender Backup-Auftrag für diesen Rechner");
    }
    Ok(())
}

pub fn missing(s: &App, r: &Req, p: &Principal) -> Reply {
    #[derive(Deserialize)]
    struct Ids {
        #[serde(deserialize_with = "nullable")]
        ids: Vec<Id>,
    }
    let q: Ids = r.json()?;
    if q.ids.len() > 1000 {
        return fail(400, "ungültige Anfrage");
    }
    backing_up(s, p)?;
    let (st, _) = store(s, p)?;
    json(&json!({"missing": q.ids.iter().filter(|id| !st.has(id)).collect::<Vec<_>>()}))
}

fn chunk_id(r: &Req) -> Result<Id, Fail> {
    r.param("id").parse().or_else(|e: &str| fail(400, e))
}

pub fn put_chunk(s: &App, r: &Req, p: &Principal) -> Reply {
    let id = chunk_id(r)?;
    backing_up(s, p)?;
    let (st, _) = store(s, p)?;
    if let Some((free, reserve)) = space(st.dir()) {
        if free - (r.body.len() as i64) < reserve && !st.has(&id) {
            // 507 beendet die Sicherung ohne neuen Versuch
            return fail(507, storage_full(free, reserve));
        }
    }
    st.put_compressed(id, &r.body).code(400)?;
    empty()
}

pub fn get_chunk(s: &App, r: &Req, p: &Principal) -> Reply {
    let id = chunk_id(r)?;
    let (st, _) = store(s, p)?;
    if !chunk_allowed(s, p, &st, &id)? {
        return fail(403, "Block gehört zu keinem Backup, das dieser Rechner gerade lesen darf");
    }
    match st.get_compressed(&id) {
        Ok(z) => Ok(([(header::CONTENT_TYPE, "application/zstd")], z).into_response()),
        Err(e) if e.is::<Missing>() => fail(404, "Chunk nicht vorhanden"),
        Err(e) => Err(e.into()),
    }
}

/// Blöcke einer Sicherung, geordnet. Bleiben nach dem ersten Lesen im
/// Speicher, solange eine Wiederherstellung sie braucht.
#[derive(Default)]
pub struct Refs {
    ids: OnceLock<Vec<Id>>,
    used: AtomicI64,
}

/// Die Nummer eines Blocks zu kennen reicht nicht. Eine Wiederherstellung
/// liest nur ihre Sicherung, ein Backup nur die Dateilisten des Vorgängers.
fn chunk_allowed(s: &Server, p: &Principal, st: &Store, id: &Id) -> Result<bool> {
    let from = match &p.restore {
        Some(r) => vec![(r.snapshot.clone(), false)],
        None => s.db.rows(
            "SELECT DISTINCT COALESCE(CASE WHEN type='backup' THEN json_extract(params,'$.parent') ELSE json_extract(params,'$.snapshot_id') END,''),type='backup'
             FROM jobs WHERE agent_id=? AND status='running' AND type IN ('backup','restore_files','restore_vm','test_vm')",
            [&p.agent],
            |r| Ok((r.get::<_, String>(0)?, r.get(1)?)),
        )?,
    };
    for (snapshot, lists_only) in from.into_iter().filter(|f| !f.0.is_empty()) {
        match snapshot_refs(s, &snapshot, lists_only, st) {
            Ok(r) if r.ids.get().is_some_and(|ids| ids.binary_search(id).is_ok()) => return Ok(true),
            Ok(_) => {}
            Err(e) => eprintln!("Backup {snapshot}: {e:#}"),
        }
    }
    Ok(false)
}

fn snapshot_refs(s: &Server, snapshot: &str, lists_only: bool, st: &Store) -> Result<Arc<Refs>> {
    let r = lock(&s.refs).entry((snapshot.to_owned(), lists_only)).or_default().clone();
    r.used.store(now(), Relaxed);
    if r.ids.get().is_none() {
        let snap = s.snapshot(snapshot)?.context("Backup nicht gefunden")?;
        let mut ids = vec![];
        if lists_only {
            snap.volumes.iter().for_each(|v| ids.extend(&v.tree));
        } else {
            snap.refs(|id| st.get(id), |id| ids.push(id))?;
        }
        ids.sort_unstable();
        ids.dedup();
        ids.shrink_to_fit();
        // War eine andere Anfrage schneller, ist ihre Liste dieselbe
        let _ = r.ids.set(ids);
    }
    Ok(r)
}

/// Vergisst Listen, die seit zehn Minuten niemand gebraucht hat.
pub fn forget_refs(s: &Server) {
    lock(&s.refs).retain(|_, r| r.used.load(Relaxed) > now() - 600);
}

// ---------- Sicherungen ----------

impl Server {
    pub fn snapshot(&self, id: &str) -> Result<Option<Snapshot>> {
        let data: Option<String> = self.db.get("SELECT data FROM snapshots WHERE id=? AND deleted=0", [id])?;
        data.map(|d| serde_json::from_str(&d).with_context(|| format!("Backup {id}"))).transpose()
    }

    pub fn snapshot_time(&self, id: &str) -> Result<i64> {
        Ok(self.db.count("SELECT time FROM snapshots WHERE id=?", [id])?)
    }
}

/// Gibt den Rechner auch bei einem Fehler wieder frei.
struct Saving<'a>(&'a Server, &'a str);

impl Drop for Saving<'_> {
    fn drop(&mut self) {
        lock(&self.0.saving).remove(self.1);
    }
}

pub fn post_snapshot(s: &App, r: &Req, p: &Principal) -> Reply {
    let mut snap: Snapshot = r.json()?;
    if snap.id.is_empty() || !snap.id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
        return fail(400, "ungültiges Backup");
    }
    // Eine nach der anderen: Das Prüfen braucht Speicher
    if !lock(&s.saving).insert(p.agent.clone()) {
        return fail(409, "ein Backup dieses Rechners wird bereits gespeichert");
    }
    let _saving = Saving(s, &p.agent);
    // Plan, Art und Zeit kommen aus dem Auftrag. Ein fremdgesteuerter Rechner
    // darf seine echten Sicherungen nicht mit gefälschten verdrängen.
    let sql = "SELECT id,plan_id,started,params FROM jobs WHERE agent_id=? AND type='backup' AND status='running' ORDER BY id DESC LIMIT 1";
    let row = s.db.row(sql, [&p.agent], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)))?;
    let Some((job, plan, started, params)) = row else { return fail(409, "kein laufender Backup-Auftrag für diesen Rechner") };
    let twice = || fail(409, "für diesen Auftrag wurde bereits ein Backup gespeichert");
    if s.db.count("SELECT COUNT(*) FROM snapshots WHERE job_id=?", [job])? > 0 {
        return twice();
    }
    let b: BackupParams = serde_json::from_str(&params)?;
    snap.agent_id.clone_from(&p.agent);
    (snap.plan_id, snap.kind, snap.imported) = (plan, if b.kind.is_empty() { "image".into() } else { b.kind }, String::new());
    let time = if started > 0 { started } else { now() };
    snap.time = jiff::Timestamp::from_second(time)?.to_string();

    let (st, storage) = store(s, p)?;
    for v in &snap.volumes {
        // Eine Liste, die einen Block wiederholt, würde endlos groß
        let mut seen = HashSet::new();
        for id in &v.tree {
            if !seen.insert(id) {
                return fail(400, format!("Verzeichnisbaum enthält einen Block mehrfach ({id})"));
            }
            if !st.has(id) {
                return fail(400, format!("Verzeichnisbaum unvollständig ({id})"));
            }
        }
    }
    // Worauf sich die Sicherung bezieht, muss auf der Platte sein
    st.flush().context("Speicherort")?;
    // Blöcke unveränderter Dateien schickt der Agent nicht noch einmal. Fehlt
    // einer davon, wäre die Sicherung nicht wiederherstellbar.
    let missing = missing_chunks(&snap, &st).context("Verzeichnisbaum nicht lesbar").code(400)?;
    if missing > 0 {
        if !b.parent.is_empty() {
            // Das nächste Backup liest dann alle Dateien neu
            let msg = format!("{missing} Datenblöcke fehlen im Speicherort, Backup nur teilweise wiederherstellbar");
            let sql = "UPDATE snapshots SET damaged=1,verified=?,verify_ok=0,verify_msg=? WHERE id=? AND agent_id=?";
            s.db.exec(sql, (now(), msg, &b.parent, &p.agent))?;
        }
        let msg = format!("Backup unvollständig: {missing} Datenblöcke fehlen im Speicherort. Das nächste Backup liest alle Dateien neu.");
        return fail(400, msg);
    }
    let sum = |f: fn(&bastion_core::model::Volume) -> i64| snap.volumes.iter().map(f).fold(0, i64::saturating_add);
    let data = serde_json::to_string(&snap)?;
    // im selben Schritt noch einmal geprüft: ein Backup je Auftrag
    let n = s.db.exec(
        "INSERT INTO snapshots(id,agent_id,plan_id,time,kind,files,bytes,new_bytes,data,storage_id,job_id,locked_until)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12 WHERE NOT EXISTS (SELECT 1 FROM snapshots WHERE job_id=?11)",
        params![
            snap.id,
            snap.agent_id,
            snap.plan_id,
            time,
            snap.kind,
            sum(|v| v.files),
            sum(|v| v.bytes),
            sum(|v| v.new_bytes),
            data,
            storage,
            job,
            s.lock_until()
        ],
    )?;
    if n == 0 {
        return twice();
    }
    // Auch als Datei, damit sich der Speicherort ohne Datenbank lesen lässt
    let name = format!("{}.json", snap.id);
    for f in [s.path(&["snapshots", &name]), st.dir().join("snapshots").join(&name)] {
        if let Err(e) = write_durable(&f, data.as_bytes()) {
            eprintln!("{}: {e:#}", f.display());
        }
    }
    let quarantine = s.db.setting_int("quarantine_at", 0);
    if quarantine > 0 && quarantine >= started {
        // Während des Laufs wurden Blöcke aussortiert: noch einmal prüfen
        let missing = missing_chunks(&snap, &st).unwrap_or(1);
        if missing > 0 {
            let msg = format!("Integritätsprüfung: {missing} Datenblöcke fehlen, Backup nur teilweise wiederherstellbar");
            s.mark_damaged(&snap.id, &msg)?;
        }
    }
    empty()
}

/// Zählt Blöcke der Sicherung, die nicht im Speicher sind.
fn missing_chunks(snap: &Snapshot, st: &Store) -> Result<usize> {
    let (mut seen, mut missing) = (HashSet::new(), 0);
    snap.refs(|id| st.get(id), |id| missing += usize::from(seen.insert(id) && !st.has(&id)))?;
    Ok(missing)
}

pub fn get_snapshot(s: &App, r: &Req, p: &Principal) -> Reply {
    let id = r.param("id");
    let Some(snap) = s.snapshot(id)? else { return fail(404, "Backup nicht gefunden") };
    let sql = "SELECT COUNT(*) FROM jobs WHERE agent_id=? AND status='running' AND type IN ('restore_files','restore_vm','test_vm')
        AND json_extract(params,'$.snapshot_id')=?";
    let allowed = match &p.restore {
        Some(r) => r.snapshot == id,
        // Eine fremde Sicherung nur, wenn sie gerade hierher zurückkommt
        None => snap.agent_id == p.agent || s.db.count(sql, [&p.agent, id])? > 0,
    };
    if allowed { json(&snap) } else { fail(403, "kein Zugriff auf dieses Backup") }
}

// ---------- Dateien ----------

fn data_file(s: &Server, r: &Req, rel: &Path) -> Reply {
    // Nur einfache Namen: So führt kein Weg aus dem Ordner hinaus
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return fail(403, "nicht erlaubt");
    }
    let path = s.dir.join(rel);
    if !path.is_file() {
        return fail(404, "404 page not found");
    }
    let data = std::fs::read(path)?;
    // Der Agent setzt einen abgebrochenen Download fort
    let from = r.header("range").strip_prefix("bytes=").and_then(|v| v.strip_suffix('-')).and_then(|v| v.parse::<usize>().ok());
    let kind = [(header::CONTENT_TYPE, "application/octet-stream")];
    match from.filter(|f| *f < data.len()) {
        Some(f) => {
            let range = [(header::CONTENT_RANGE, format!("bytes {f}-{}/{}", data.len() - 1, data.len()))];
            Ok((axum::http::StatusCode::PARTIAL_CONTENT, kind, range, data[f..].to_vec()).into_response())
        }
        None => Ok((kind, data).into_response()),
    }
}

pub fn download(s: &App, r: &Req, p: &Principal) -> Reply {
    if p.restore.as_ref().is_some_and(|x| x.guest) {
        return fail(403, "Kein Download mit VM-Ticket");
    }
    let rel = Path::new(r.param("path"));
    if !rel.starts_with("agents") && !rel.starts_with("rescue") {
        return fail(403, "nicht erlaubt");
    }
    data_file(s, r, rel)
}

/// Offen für alle: Bei der Installation gibt es noch keine Anmeldung.
pub fn public_download(s: &App, r: &Req, (): &()) -> Reply {
    data_file(s, r, &Path::new("agents").join(r.param("path")))
}

/// Uhrzeit und Zeitzone, damit das Rettungssystem Zeiten wie der Server zeigt.
pub fn time(_: &App, _: &Req, (): &()) -> Reply {
    let (tz, now) = (jiff::tz::TimeZone::system(), jiff::Timestamp::now());
    let mut zones = vec![];
    for t in tz.preceding(now).take(20) {
        zones.push(json!({"from": t.timestamp().as_second(), "offset": t.offset().seconds()}));
    }
    if zones.len() < 20 {
        let first = tz.preceding(now).last().map_or(now, |t| t.timestamp() - jiff::SignedDuration::from_secs(1));
        zones.push(json!({"from": 0, "offset": tz.to_offset(first).seconds()}));
    }
    json(&json!({"now": now.as_second(), "zones": zones}))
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
