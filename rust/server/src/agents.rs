//! Schnittstelle für die Agents.

use crate::auth::{Principal, agent_id, sha, token};
use crate::clones::{check_identity, check_machine};
use crate::db::now;
use crate::http::{App, Code, Fail, Reply, Req, blocking, empty, fail, json, ok, read_body, split};
use crate::jobs::{
    ACRONIS_SCAN, BACKUP, BackupParams, IMPORT, ONLINE, RESTORE_VM, TEST_VM, VMWARE_ATTACH, connection_failure, is_restore, parse_mac,
    space, space_verdict, storage_full,
};
use crate::plans::list;
use crate::snapshots::Contents;
use crate::state::{Server, lock};
use crate::{imports, vmware};
use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use bastion_core::model::{Id, Snapshot, nullable};
use bastion_core::store::{Missing, Store};
use rusqlite::params;
use serde::{Deserialize, Serialize};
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
    pub hostname: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub version: String,
    #[serde(deserialize_with = "nullable")]
    pub ips: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub macs: Vec<String>,
    pub layout: Option<Value>,
    pub machine_id: String,
    pub hardware: Option<Value>,
    /// SID des Windows, leer auf allen anderen.
    pub sid: Option<String>,
    pub running_job: i64,
    pub lists: bool,
    pub vms: Option<Vec<Value>>,
    pub vm_target: Option<Value>,
    /// Arbeitsspeicher des Hosts, öfter als der Rest von `vm_target`.
    pub vm_memory: Option<Value>,
    /// Nach einer Wiederherstellung: welcher Auftrag das war.
    pub restored: Option<Value>,
    /// Der betreute VMware-Host antwortet nicht. Dass jemand für ihn fragt, ist kein Lebenszeichen.
    pub unreachable: bool,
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
    let (clone, reachable) = blocking(move || {
        let i: Info = req.json()?;
        Ok((arrived(&s1, &p.agent, &i)?, !i.unreachable))
    })
    .await?;
    if let Some(r) = clone {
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
            if reachable {
                blocking(move || Ok(s.db.exec("UPDATE agents SET last_seen=? WHERE id=?", (now(), agent))?)).await?;
            }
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
    if now() - seen >= ONLINE && !i.unreachable {
        s.publish("agent", &json!({"id": agent, "online": true}));
    }
    let text = |v: &Option<Value>| v.as_ref().map(Value::to_string);
    s.db.exec(
        "UPDATE agents SET hostname=?,os=?,os_version=?,arch=?,version=?,ips=?,macs=?,last_seen=?,layout=COALESCE(?,layout),
         vm_target=COALESCE(?,vm_target),hardware=COALESCE(?,hardware),sid=COALESCE(?,sid) WHERE id=?",
        params![
            i.hostname,
            i.os,
            i.os_version,
            i.arch,
            i.version,
            json!(i.ips).to_string(),
            json!(i.macs).to_string(),
            if i.unreachable { seen } else { now() },
            text(&i.layout),
            text(&i.vm_target),
            text(&i.hardware),
            i.sid,
            agent
        ],
    )?;
    if let Some(m) = &i.vm_memory {
        s.db.exec("UPDATE agents SET vm_target=json_patch(vm_target,?) WHERE id=? AND vm_target LIKE '{%'", (m.to_string(), agent))?;
    }
    if let Some(vms) = &i.vms {
        crate::machines::save_vms(s, agent, vms)?;
    }
    s.close_forgotten(agent, i.running_job)?;
    lock(&s.lists).set_able(agent, i.lists);
    Ok(None)
}

// ---------- Meldungen zu einem Auftrag ----------

struct Job {
    id: i64,
    status: String,
    typ: String,
}

impl Job {
    /// Meldet das Rettungssystem in der neuen VM und nicht ihr Host?
    fn in_vm(&self, p: &Principal) -> bool {
        p.restore.is_some() && [RESTORE_VM, TEST_VM].contains(&&*self.typ)
    }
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

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Progress {
    percent: f64,
    files: i64,
    bytes: i64,
    total: i64,
    message: String,
    #[serde(skip_serializing, deserialize_with = "nullable")]
    log: Vec<String>,
    #[serde(skip_serializing)]
    control: bool,
}

pub fn progress(s: &App, r: &Req, p: &Principal) -> Reply {
    let j = job(s, r, p)?;
    let x: Progress = r.json()?;
    if j.status == "failed" || j.status == "canceled" {
        // Der Server hat den Auftrag schon beendet: Der Agent soll aufhören
        return json(&json!({"cancel": true}));
    }
    if j.in_vm(p) {
        // Den Auftrag selbst führt der Host weiter
        s.append_log(j.id, &x.log)?;
        s.db.exec("UPDATE vm_guest SET progress=? WHERE job_id=?", (serde_json::to_string(&x)?, j.id))?;
        return json(&s.wish(j.id, false)?);
    }
    s.db.exec("UPDATE jobs SET status='running' WHERE id=? AND status='waiting'", [j.id])?;
    let sql = "UPDATE jobs SET percent=?,message=?,files=?,bytes=?,total=?,updated=?,control=? WHERE id=?";
    s.db.exec(sql, (x.percent, x.message, x.files, x.bytes, x.total, now(), x.control, j.id))?;
    s.append_log(j.id, &x.log)?;
    s.speeds.track(j.id, x.bytes);
    s.publish_job(j.id);
    let mut reply = s.wish(j.id, true)?;
    if p.restore.is_none() && !p.rescue {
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
    let mut res: Value = r.json()?;
    let ignored = || json(&json!({"ok": "ignored"}));
    if !["running", "waiting", "queued"].contains(&&*j.status) {
        return ignored();
    }
    if j.in_vm(p) {
        if j.typ == RESTORE_VM
            && res["success"] == true
            && res["report"]["agentless"] != true
            && let Err(e) = check_identity(s, j.id)
        {
            (res["success"], res["message"]) = (json!(false), json!(format!("{e:#}")));
        }
        // Was seit der letzten Meldung dazukam, sonst fehlte das Ende
        let log: Vec<String> = serde_json::from_value(res["log"].take()).unwrap_or_default();
        if s.db.exec("UPDATE vm_guest SET result=? WHERE job_id=? AND result='null'", (res.to_string(), j.id))? > 0 {
            s.append_log(j.id, &log)?;
        }
        s.db.exec("DELETE FROM restore_tokens WHERE job_id=?", [j.id])?;
        return ok();
    }
    let stores = [BACKUP, IMPORT].contains(&&*j.typ);
    let flag = |k: &str| res[k].as_bool().unwrap_or(false);
    let mut message = res["message"].as_str().unwrap_or("");
    let canceled = s.db.count("SELECT cancel FROM jobs WHERE id=?", [j.id])? != 0;
    let mut status = match (flag("success"), flag("waiting")) {
        (true, true) => "waiting",
        (true, false) => "success",
        _ if canceled => "canceled",
        _ => "failed",
    };
    let sql = if stores { "SELECT id FROM snapshots WHERE job_id=?" } else { "SELECT snapshot_id FROM jobs WHERE id=?" };
    let snapshot: String = s.db.get(sql, [j.id])?.unwrap_or_default();
    if stores && status == "success" && snapshot.is_empty() {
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
    if j.typ == BACKUP && status == "success" && flag("again") {
        s.retry_when_ready(j.id);
    }
    if j.typ == BACKUP {
        if status == "failed" && res["missing"].as_array().is_some_and(|m| !m.is_empty()) {
            s.db.exec("UPDATE jobs SET params=json_set(params,'$.missing',json(?)) WHERE id=?", (res["missing"].to_string(), j.id))?;
        }
        s.follow_backups()?;
    }
    match &*j.typ {
        IMPORT | ACRONIS_SCAN => {
            imports::scrub_secrets(s)?;
            if j.typ == ACRONIS_SCAN && res["catalog"].is_object() {
                imports::store_catalog(s, j.id, &res["catalog"])?;
            }
        }
        VMWARE_ATTACH if res["vmware"].is_object() => vmware::attached(s, j.id, flag("success"), &res["vmware"])?,
        _ => {}
    }
    if status != "waiting" && (is_restore(&j.typ) || p.rescue) {
        s.db.exec("DELETE FROM vm_guest WHERE job_id=?", [j.id])?;
        s.db.exec("DELETE FROM restore_tokens WHERE job_id=?", [j.id])?;
    }
    if status == "success" && is_restore(&j.typ) {
        s.record_restore(j.id, &j.typ, &res)?;
    }
    s.speeds.forget(j.id);
    s.publish_job(j.id);
    if status == "failed" {
        crate::mail::failed(s, vec![j.id]);
    }
    if status == "success" && j.typ == BACKUP {
        s.apply_retention(&snapshot)?;
    }
    if status == "success" && j.typ == IMPORT {
        imports::then_vm(s, j.id, &snapshot)?;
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
        crate::mail::failed(s, vec![j.id]);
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
    let sql = "SELECT EXISTS (SELECT 1 FROM jobs WHERE agent_id=? AND type IN ('backup','import_image') AND status='running')";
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
    json(&json!({"missing": q.ids.iter().filter(|id| !st.has(id)).collect::<Vec<_>>(), "bundles": true}))
}

fn chunk_id(r: &Req) -> Result<Id, Fail> {
    r.param("id").parse().or_else(|e: &str| fail(400, e))
}

pub fn put_chunk(s: &App, r: &Req, p: &Principal) -> Reply {
    let id = chunk_id(r)?;
    backing_up(s, p)?;
    put_all(s, p, &[(id, &r.body)])
}

/// Mehrere Blöcke, je Nummer, Länge und verdichteter Inhalt.
pub fn put_bundle(s: &App, r: &Req, p: &Principal) -> Reply {
    backing_up(s, p)?;
    put_all(s, p, &unbundle(&r.body).context("Bündel nicht lesbar").code(400)?)
}

fn unbundle(mut b: &[u8]) -> Option<Vec<(Id, &[u8])>> {
    let mut out = vec![];
    while !b.is_empty() {
        let (id, rest) = b.split_first_chunk()?;
        let (len, rest) = rest.split_first_chunk()?;
        let (z, rest) = rest.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        out.push((Id(*id), z));
        b = rest;
    }
    Some(out)
}

fn put_all(s: &Server, p: &Principal, blocks: &[(Id, &[u8])]) -> Reply {
    let (st, _) = store(s, p)?;
    let size: usize = blocks.iter().map(|b| b.1.len()).sum();
    if let Some((free, reserve)) = space(st.dir())
        && free - (size as i64) < reserve
        && blocks.iter().any(|b| !st.has(&b.0))
    {
        // 507 beendet die Sicherung ohne neuen Versuch
        return fail(507, storage_full(free, reserve));
    }
    blocks.iter().try_for_each(|(id, z)| st.put_compressed(*id, z)).code(400)?;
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
            Err(e) => log!("Backup {snapshot}: {e:#}"),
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
    let sql = "SELECT id,plan_id,started,params,type FROM jobs WHERE agent_id=? AND type IN ('backup','import_image') AND status='running' ORDER BY id DESC LIMIT 1";
    let row = s.db.row(sql, [&p.agent], |r| {
        Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
    })?;
    let Some((job, plan, started, params, typ)) = row else { return fail(409, "kein laufender Backup-Auftrag für diesen Rechner") };
    let twice = || fail(409, "für diesen Auftrag wurde bereits ein Backup gespeichert");
    if s.db.count("SELECT COUNT(*) FROM snapshots WHERE job_id=?", [job])? > 0 {
        return twice();
    }
    let (mut parent, mut note) = (String::new(), String::new());
    if typ == IMPORT {
        imports::complete(s, &mut snap, &params)?;
    } else {
        let b: BackupParams = serde_json::from_str(&params)?;
        snap.agent_id.clone_from(&p.agent);
        (snap.plan_id, snap.kind, snap.imported) = (plan, if b.kind.is_empty() { "image".into() } else { b.kind }, String::new());
        snap.time = jiff::Timestamp::from_second(if started > 0 { started } else { now() })?.to_string();
        (parent, note) = (b.parent, b.note);
    }
    let time = snap.time.parse::<jiff::Timestamp>()?.as_second();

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
    let all = Contents::of(&snap, &st).code(400)?;
    let missing = all.missing(&st);
    if missing > 0 {
        if !parent.is_empty() {
            // Das nächste Backup liest dann alle Dateien neu
            let msg = format!("{missing} Datenblöcke fehlen im Speicherort, Backup nur teilweise wiederherstellbar");
            let sql = "UPDATE snapshots SET damaged=1,verified=?,verify_ok=0,verify_msg=? WHERE id=? AND agent_id=?";
            s.db.exec(sql, (now(), msg, &parent, &p.agent))?;
        }
        let msg = format!("Backup unvollständig: {missing} Datenblöcke fehlen im Speicherort. Das nächste Backup liest alle Dateien neu.");
        return fail(400, msg);
    }
    let sum = |f: fn(&bastion_core::model::Volume) -> i64| snap.volumes.iter().map(f).fold(0, i64::saturating_add);
    let data = serde_json::to_string(&snap)?;
    // im selben Schritt noch einmal geprüft: ein Backup je Auftrag
    let n = s.db.exec(
        "INSERT INTO snapshots(id,agent_id,plan_id,time,kind,files,bytes,new_bytes,data,storage_id,job_id,locked_until,note)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13 WHERE NOT EXISTS (SELECT 1 FROM snapshots WHERE job_id=?11)",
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
            s.lock_until(),
            note
        ],
    )?;
    if n == 0 {
        return twice();
    }
    s.save_snapshot_file(st.dir(), &snap.id, &data);
    if let Err(e) = s.complete(&snap, &all) {
        log!("Prüfung von {}: {e:#}", snap.id);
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
    crate::tasks::background(s, "Verzeichnis", move |s| {
        s.build_index(&snap.id);
        Ok(())
    });
    empty()
}

/// Zählt Blöcke der Sicherung, die nicht im Speicher sind.
pub fn missing_chunks(snap: &Snapshot, st: &Store) -> Result<usize> {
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
    crate::http::file(r, &s.dir.join(rel), None)
}

pub fn download(s: &App, r: &Req, p: &Principal) -> Reply {
    if p.restore.as_ref().is_some_and(|x| x.guest) {
        return fail(403, "Kein Download mit VM-Ticket");
    }
    let rel = Path::new(r.param("path"));
    if !rel.starts_with("agents") && !rel.starts_with("rescue") {
        return fail(403, "nicht erlaubt");
    }
    match rel.strip_prefix("rescue").ok().and_then(Path::to_str) {
        Some(name) => crate::rescue::part(s, r, name),
        None => data_file(s, r, rel),
    }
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
    json(&json!({"now": now.as_second(), "zones": zones, "version": crate::VERSION}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle() {
        let b = [&[7; 32][..], &2u32.to_le_bytes(), b"ab", &[8; 32], &0u32.to_le_bytes()].concat();
        assert_eq!(unbundle(&b).unwrap(), [(Id([7; 32]), &b"ab"[..]), (Id([8; 32]), &b""[..])]);
        assert_eq!(unbundle(&[]).unwrap(), []);
        assert!((1..b.len()).filter(|n| *n != 38).all(|n| unbundle(&b[..n]).is_none()), "abgeschnitten");
    }
}
