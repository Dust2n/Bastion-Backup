//! Regelmäßig prüfen, ob sich Sicherungen wiederherstellen lassen: ganz lesen
//! oder als VM ohne Netz starten.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json};
use crate::jobs::{self, Retry, TEST_VM};
use crate::machines::{vm_backups, vm_names};
use crate::schedule::clock;
use crate::snapshots::start_verify;
use crate::state::{Server, lock};
use crate::vmrestore::{IMAGE_TEST, all_targets, check_vlan};
use anyhow::{Context, Result, bail, ensure};
use axum::http::Method;
use bastion_core::layout::image_disks;
use jiff::{ToSpan, ZonedDateTime};
use rusqlite::Row;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Ein Zeitplan gehört zu einer VM, auch wenn sie umbenannt wird. Die
/// Kennungen mit `@` stehen für den ganzen Rechner.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Rule {
    recovery_switch: String,
    recovery_vlan: i64,
    source: String,
    vm: String,
    target: String,
    storage: String,
    /// -1 täglich, 0 Sonntag bis 6 Samstag
    day: i64,
    clock: String,
}

const RULE: &str = "SELECT source,vm,target,storage,recovery_switch,weekday,clock,recovery_vlan FROM boot_rules";

fn rule(r: &Row) -> rusqlite::Result<Rule> {
    Ok(Rule {
        source: r.get(0)?,
        vm: r.get(1)?,
        target: r.get(2)?,
        storage: r.get(3)?,
        recovery_switch: r.get(4)?,
        day: r.get(5)?,
        clock: r.get(6)?,
        recovery_vlan: r.get(7)?,
    })
}

/// `@check-image` und ähnliche lesen die Sicherung nur, ohne VM.
fn only_read(scope: &str) -> Option<&str> {
    scope.strip_prefix("@check-").filter(|k| ["files", "image", "vm"].contains(k))
}

/// Sucht die neueste Sicherung und prüft, ob der Test damit möglich ist.
fn prepare(s: &Server, r: &Rule) -> Result<Value> {
    ensure!(!r.source.is_empty() && !r.vm.is_empty(), "VM und Quellhost auswählen");
    let image = r.vm == IMAGE_TEST;
    let mut p = json!({"source": r.source, "vm": r.vm, "name": ""});
    if let Some(kind) = only_read(&r.vm).or(image.then_some("image")) {
        let sql = "SELECT id,damaged<>0 OR (verified<>0 AND verify_ok<>1) FROM snapshots WHERE deleted=0 AND agent_id=? AND kind=?
            ORDER BY time DESC,rowid DESC LIMIT 1";
        let row = s.db.row(sql, (&r.source, kind), |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?;
        let (id, broken) = row.context("Keine passende Sicherung für diese Maschine vorhanden")?;
        p["snapshot_id"] = json!(id);
        if !image {
            p["volume"] = json!("");
            return Ok(p);
        }
        ensure!(!broken, "Das neueste Systemabbild hat einen Prüffehler");
        let snap = s.snapshot(&id)?.context("Backup nicht gefunden")?;
        image_disks(&snap)?;
        p["volume"] = json!(snap.hostname);
    } else {
        let backups = vm_backups(s, &r.source)?.remove(&(r.source.clone(), r.vm.clone())).unwrap_or_default();
        let b = backups.first().context("Kein VM-Backup für diesen Gast vorhanden")?;
        ensure!(!b.broken, "Die neueste Sicherung ist beschädigt oder hat einen Prüffehler");
        ensure!(!b.name.is_empty(), "Kein VM-Name im Backup");
        (p["snapshot_id"], p["volume"]) = (json!(b.snapshot_id), json!(b.name));
    }
    let t = all_targets(s)?.into_iter().find(|t| t.agent == r.target && t.can("boot_test"));
    let t = t.context("Kein Testhost mit geeignetem Bastion-Agent verfügbar")?;
    ensure!(t.online, "Testhost ist offline");
    if image {
        let fits = t.can("image_vm") && t.can("image_boot_test") && t.has_network(&r.recovery_switch);
        ensure!(fits, "Aktuellen Testhost und Rettungsnetz für das Systemabbild wählen");
        check_vlan(r.recovery_vlan)?;
        (p["recovery_switch"], p["recovery_vlan"]) = (json!(r.recovery_switch), json!(r.recovery_vlan));
    }
    if t.has_storages() {
        ensure!(t.has("storages", &r.storage), "Test-Speicherort ist nicht verfügbar");
        p["storage"] = json!(r.storage);
    } else {
        ensure!(r.storage.is_empty(), "Test-Speicherort ist nicht verfügbar");
    }
    Ok(p)
}

fn queue(s: &App, r: &Rule, by: &str) -> Result<i64> {
    let _one = lock(&s.enqueue);
    let p = prepare(s, r)?;
    let sql = "SELECT COUNT(*) FROM jobs WHERE type IN ('test_vm','verify') AND status IN ('queued','running')
        AND json_extract(params,'$.source')=? AND json_extract(params,'$.vm')=?";
    ensure!(s.db.count(sql, [&r.source, &r.vm])? == 0, "Dieser Test läuft bereits oder ist eingeplant");
    let snapshot = p["snapshot_id"].as_str().unwrap_or("");
    if only_read(&r.vm).is_some() {
        let id = start_verify(s, snapshot, by, &r.source, &r.vm)?;
        s.db.audit(by, "verify", &format!("#{id} {snapshot}"));
        return Ok(id);
    }
    let id = s.enqueue_locked(&r.target, 0, TEST_VM, &p, by, &Retry::default())?;
    s.db.audit(by, "test_vm", &format!("#{id} {snapshot} / {} → {}", p["volume"].as_str().unwrap_or(""), r.target));
    Ok(id)
}

fn zone() -> String {
    ZonedDateTime::now().strftime("%Z").to_string()
}

pub fn show(s: &App, r: &Req, _: &User) -> Reply {
    let (source, vm) = (r.query("source"), r.query("vm"));
    let saved = s.db.row(&format!("{RULE} WHERE source=? AND vm=?"), [source, vm], rule)?;
    let filter = "WHERE j.type IN ('test_vm','verify') AND json_extract(j.params,'$.source')=? AND json_extract(j.params,'$.vm')=?";
    json(&json!({"rule": saved, "recent": jobs::query(s, filter, &[&source, &vm], 5)?, "zone": zone()}))
}

pub fn change(s: &App, r: &Req, u: &User) -> Reply {
    let mut x: Rule = r.fields()?;
    if x.vm.is_empty() || x.source.is_empty() {
        return fail(400, "VM fehlt");
    }
    if r.method == Method::POST {
        return json(&json!({"job_id": queue(s, &x, &u.name).code(409)?}));
    }
    if r.method == Method::DELETE {
        s.db.exec("DELETE FROM boot_rules WHERE source=? AND vm=?", [&x.source, &x.vm])?;
    } else {
        let Some(at) = clock(&x.clock).ok().filter(|_| (-1..=6).contains(&x.day)) else {
            return fail(400, "Uhrzeit oder Wochentag ungültig");
        };
        prepare(s, &x).code(400)?;
        x.clock = at.strftime("%H:%M").to_string();
        let sql = "INSERT INTO boot_rules(source,vm,target,storage,recovery_switch,weekday,clock,recovery_vlan) VALUES(?,?,?,?,?,?,?,?)
            ON CONFLICT(source,vm) DO UPDATE SET target=excluded.target,storage=excluded.storage,recovery_switch=excluded.recovery_switch,
            weekday=excluded.weekday,clock=excluded.clock,recovery_vlan=excluded.recovery_vlan";
        s.db.exec(sql, (&x.source, &x.vm, &x.target, &x.storage, &x.recovery_switch, x.day, &x.clock, x.recovery_vlan))?;
    }
    s.db.audit(&u.name, "test_vm_schedule", &format!("{} {}", r.method, json!(x)));
    json(&json!({"ok": true}))
}

/// Startet fällige Tests. Ein versäumter wird nicht nachgeholt, er belastet
/// den Testhost sonst mitten am Tag.
pub fn scheduled(s: &App, last: &ZonedDateTime, cur: &ZonedDateTime) -> Result<()> {
    let recent = cur.checked_sub(1.minute())?;
    let paused = cur.timestamp().as_second() - last.timestamp().as_second() > 120;
    let last = if paused { &recent } else { last };
    let (date, day) = (cur.date().to_string(), cur.weekday().to_sunday_zero_offset());
    let sql = format!("{RULE} WHERE (weekday=-1 OR weekday=?) AND last_day<>?");
    for r in s.db.rows(&sql, (day, &date), rule)? {
        let at = clock(&r.clock).ok().and_then(|t| cur.date().to_datetime(t).to_zoned_datetime(cur.time_zone().clone()).ok());
        if !at.is_some_and(|t| t > *last && t <= *cur) {
            continue;
        }
        s.db.exec("UPDATE boot_rules SET last_day=? WHERE source=? AND vm=?", (&date, &r.source, &r.vm))?;
        let Err(e) = queue(s, &r, "Zeitplan") else { continue };
        let (typ, agent) = if only_read(&r.vm).is_some() { ("verify", "") } else { (TEST_VM, &*r.target) };
        let sql =
            "INSERT INTO jobs(agent_id,type,params,status,created,finished,message,created_by) VALUES(?,?,?,'failed',?,?,?,'Zeitplan')";
        let id = s.db.insert(sql, (agent, typ, json!(r).to_string(), now(), now(), format!("{e:#}")))?;
        s.publish_job(id);
        crate::mail::failed(s, vec![id]);
    }
    Ok(())
}

/// Was sich an einem Rechner prüfen lässt. `false`: nur noch der Zeitplan ist
/// da, die Sicherungen sind weg.
pub fn scopes(s: &Server, agent: &str) -> Result<Value> {
    let mut out = json!({});
    for vm in s.db.column::<String>("SELECT vm FROM boot_rules WHERE source=?", [agent])? {
        out[vm] = json!(false);
    }
    for kind in s.db.column::<String>("SELECT DISTINCT kind FROM snapshots WHERE agent_id=? AND deleted=0", [agent])? {
        if kind == "image" {
            out[IMAGE_TEST] = json!(true);
        }
        out[format!("@check-{kind}")] = json!(true);
    }
    Ok(out)
}

/// Alles, was sich testen lässt, mit Zeitplan und letztem Ergebnis.
pub fn list(s: &App, _: &Req, _: &User) -> Reply {
    let hosts: HashMap<String, String> =
        s.db.rows("SELECT id,hostname FROM agents WHERE hostname<>''", [], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
    let mut tests: HashMap<(String, String), Value> = HashMap::new();
    let mut add = |source: &str, vm: &str, name: &str, available: bool| {
        if let Some(host) = hosts.get(source) {
            let name = if name.is_empty() { host } else { name };
            let test = json!({"source": source, "host": host, "vm": vm, "name": name, "available": available, "rule": null, "last": null});
            tests.entry((source.to_owned(), vm.to_owned())).or_insert(test);
        }
    };
    let sql = "SELECT DISTINCT agent_id,kind FROM snapshots WHERE deleted=0";
    for (id, kind) in s.db.rows(sql, [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        add(&id, &format!("@check-{kind}"), "", true);
        if kind == "image" {
            add(&id, IMAGE_TEST, "", true);
        }
    }
    let names = vm_names(s)?;
    for ((host, id), (name, backups)) in &names {
        if *backups {
            add(host, id, name, true);
        }
    }
    let rules = s.db.rows(RULE, [], rule)?;
    for r in &rules {
        let name = names.get(&(r.source.clone(), r.vm.clone())).map_or("", |n| &n.0);
        add(&r.source, &r.vm, name, false);
    }
    for r in rules {
        if let Some(t) = tests.get_mut(&(r.source.clone(), r.vm.clone())) {
            t["rule"] = json!(r);
        }
    }
    let latest = "SELECT MAX(id) FROM jobs WHERE type IN ('test_vm','verify') AND json_extract(params,'$.source')<>''
        GROUP BY json_extract(params,'$.source'),json_extract(params,'$.vm')";
    let sql =
        format!("SELECT id,json_extract(params,'$.source'),COALESCE(json_extract(params,'$.vm'),'') FROM jobs WHERE id IN ({latest})");
    let of: HashMap<i64, (String, String)> = s.db.rows(&sql, [], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?.into_iter().collect();
    for j in jobs::query(s, &format!("WHERE j.id IN ({latest})"), &[], -1)? {
        if let Some(t) = of.get(&j.id).and_then(|k| tests.get_mut(k)) {
            t["last"] = json!(j);
        }
    }
    let mut out: Vec<_> = tests.into_values().collect();
    out.sort_by_cached_key(|t| ["name", "vm", "source"].map(|k| t[k].as_str().unwrap_or("").to_owned()));
    json(&json!({"tests": out, "zone": zone()}))
}

/// Ein Auftrag kann lange gewartet haben: Gibt es Sicherung und Testhost noch?
pub fn still_possible(s: &Server, agent: &str, p: &Value) -> Result<()> {
    let text = |k: &str| p[k].as_str().unwrap_or("");
    let (kind, needs) = if text("vm") == IMAGE_TEST { ("image", "$.image_boot_test") } else { ("vm", "$.boot_test") };
    let sql =
        "SELECT COUNT(*) FROM snapshots WHERE id=? AND deleted=0 AND damaged=0 AND (verified=0 OR verify_ok=1) AND kind=? AND agent_id=?
        AND EXISTS(SELECT 1 FROM agents WHERE id=? AND removed=0 AND json_extract(NULLIF(vm_target,''),?)=1)";
    if s.db.count(sql, [text("snapshot_id"), kind, text("source"), agent, needs])? != 1 {
        bail!("Testziel oder VM-Backup nicht mehr verfügbar");
    }
    Ok(())
}
