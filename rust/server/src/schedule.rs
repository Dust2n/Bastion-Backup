//! Zeitplan: startet Sicherungen, räumt auf und prüft die Daten.

use crate::cron::Cron;
use crate::db::now;
use crate::http::App;
use crate::jobs::{BACKUP, CLEAN, SCRUB};
use crate::machines::LAPTOPS;
use crate::plans::Plan;
use crate::snapshots::{scheduled_verify, verify_block};
use crate::state::{Server, human, lock};
use crate::tasks::Task;
use anyhow::{Context, Result, bail, ensure};
use bastion_core::model::{Id, Snapshot};
use bastion_core::store::{Missing, Store};
use jiff::civil::Time;
use jiff::{SignedDuration, ToSpan, ZonedDateTime};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::atomic::{
    AtomicUsize,
    Ordering::{Relaxed, SeqCst},
};
use std::sync::{Arc, Mutex, OnceLock, TryLockError};
use std::time::{Duration, SystemTime};

/// So lange wartet eine Wiederherstellung auf ihren Rechner.
pub const RESTORE_QUEUE_HOURS: i64 = 24;
/// So weit zurück werden Zeitpläne nach einer Pause nachgeholt.
const CATCH_UP_DAYS: i64 = 7;

/// Meldet einen Fehler, ohne den Rest aufzuhalten.
fn report(what: &str, r: Result<()>) {
    if let Err(e) = r {
        log!("{what}: {e:#}");
    }
}

pub fn clock(v: &str) -> Result<Time> {
    let bad = || format!("\"{v}\" ist keine Uhrzeit (HH:MM, z. B. 03:30)");
    let (h, m) = v.split_once(':').filter(|(_, m)| m.len() == 2).with_context(bad)?;
    Time::new(h.parse().with_context(bad)?, m.parse().with_context(bad)?, 0, 0).with_context(bad)
}

/// Lag diese Uhrzeit in der Zeit nach `a` bis einschließlich `b`?
fn crossed(a: &ZonedDateTime, b: &ZonedDateTime, time: &str) -> bool {
    let Ok(time) = clock(time) else { return false };
    (0..=CATCH_UP_DAYS)
        .filter_map(|d| b.date().checked_sub(d.days()).ok()?.to_datetime(time).to_zoned_datetime(b.time_zone().clone()).ok())
        .any(|t| t > *a && t <= *b)
}

/// Läuft alle 30 Sekunden, in einem eigenen Thread.
pub fn run(s: &Arc<Server>) {
    let mut last = start(s);
    while !s.stopping() {
        std::thread::sleep(Duration::from_secs(1));
        let cur = ZonedDateTime::now();
        if cur.timestamp().as_second() - last.timestamp().as_second() < 30 {
            // zurückgestellte Uhr
            if cur < last {
                last = cur;
            }
            continue;
        }
        tick(s, &last, &cur);
        last = cur;
    }
}

/// Bis wohin die Zeitpläne schon bearbeitet sind. Was in eine Pause des
/// Servers fiel, wird einmal nachgeholt.
fn start(s: &Server) -> ZonedDateTime {
    let cur = ZonedDateTime::now();
    let sec = s.db.setting_int("sched_last", 0);
    let Ok(last) = jiff::Timestamp::from_second(sec) else { return cur };
    let last = last.to_zoned_datetime(cur.time_zone().clone());
    if sec <= 0 || last > cur {
        return cur;
    }
    last.max(&cur - SignedDuration::from_hours(CATCH_UP_DAYS * 24))
}

fn tick(s: &Arc<Server>, last: &ZonedDateTime, cur: &ZonedDateTime) {
    report("Zeitplan", start_plans(s, last, cur));
    let due = |key: &str, default: &str| crossed(last, cur, &s.db.setting(key, default));
    let background = |what: &'static str, f: fn(&Arc<Server>) -> Result<()>| {
        let s = s.clone();
        std::thread::spawn(move || report(what, f(&s)));
    };
    if due("gc_time", "03:30") {
        background("Bereinigung", |s| {
            clean(s, "Zeitplan")?;
            prune_history(s)
        });
    }
    if due("scrub_time", "") {
        background("Integritätsprüfung", |s| scrub(s, "Zeitplan"));
    }
    if due("verify_time", "04:30") {
        report("Restore-Prüfung", scheduled_verify(s));
    }
    if !s.db.setting("dr_passphrase", "").is_empty() && due("dr_time", "02:15") {
        background("Server-Backup", |s| s.back_up_server("Zeitplan").map(drop));
    }
    if crossed(last, cur, "08:00") {
        background("E-Mail", crate::mail::stale);
    }
    report("Verteilung", crate::rollout::due(s));
    report("Offline-Meldung", gone_offline(s));
    report("Aufträge", expire(s));
    report("Starttests", crate::boottest::scheduled(s, last, cur));
    report("Importe", crate::imports::scrub_secrets(s));
    s.flush_stores();
    s.login.sweep();
    s.codes.sweep();
    crate::agents::forget_refs(s);
    report("Zeitplan", s.db.set_setting("sched_last", &cur.timestamp().as_second().to_string()).map_err(Into::into));
}

fn start_plans(s: &Server, last: &ZonedDateTime, cur: &ZonedDateTime) -> Result<()> {
    for p in s.plans()?.iter().filter(|p| p.enabled && !p.schedule.is_empty()) {
        if Cron::parse(&p.schedule).ok().and_then(|c| c.next(last)).is_some_and(|t| t <= *cur) {
            s.queue_plan(p, "Zeitplan", true)?;
        }
    }
    Ok(())
}

fn gone_offline(s: &Server) -> Result<()> {
    let t = now();
    for id in s.db.column::<String>("SELECT id FROM agents WHERE last_seen>? AND last_seen<=? AND removed=0", [t - 150, t - 120])? {
        s.publish("agent", &json!({"id": id, "online": false}));
    }
    Ok(())
}

// ---------- Aufträge, die niemand beendet ----------

fn expire(s: &Arc<Server>) -> Result<()> {
    let t = now();
    let announce = |ids: Vec<i64>| {
        for id in &ids {
            s.speeds.forget(*id);
            s.publish_job(*id);
        }
        crate::mail::failed(s, ids);
    };
    let hours = s.db.setting_int("queue_expire_hours", 24);
    if hours > 0 {
        let msg = format!("Rechner hat den Auftrag {hours} Stunden lang nicht abgeholt (ausgeschaltet oder nicht erreichbar)");
        // Ein Laptop holt sein Backup nach, sobald er wieder verbunden ist
        let sql = format!(
            "UPDATE jobs SET status='failed',message=?,finished=? WHERE type='backup' AND status='queued' AND created<?
            AND agent_id NOT IN {LAPTOPS} RETURNING id"
        );
        announce(s.db.column(&sql, (msg, t, t - hours * 3600))?);
    }
    let msg = format!(
        "Zielmaschine hat die Wiederherstellung {RESTORE_QUEUE_HOURS} Stunden lang nicht abgeholt (ausgeschaltet oder nicht erreichbar). Sie wurde nicht gestartet."
    );
    let sql = "UPDATE jobs SET status='failed',message=?,finished=? WHERE type IN ('restore_files','restore_image','restore_vm')
        AND status='queued' AND created<? RETURNING id";
    announce(s.db.column(sql, (msg, t, t - RESTORE_QUEUE_HOURS * 3600))?);

    let sql = "UPDATE jobs SET status='failed',message='Starttest nach einer Stunde in der Warteschlange verworfen',finished=?
        WHERE type='test_vm' AND status='queued' AND created<? RETURNING id";
    announce(s.db.column(sql, (t, t - 3600))?);

    // Agents melden sich bei der Arbeit alle paar Sekunden
    let stall = s.db.setting_int("job_stall_minutes", 30);
    if stall > 0 {
        let msg = format!("Rechner hat sich seit über {stall} Minuten nicht mehr gemeldet");
        let sql = "UPDATE jobs SET status=CASE WHEN cancel=1 THEN 'canceled' ELSE 'failed' END,message=?,finished=?
            WHERE status='running' AND agent_id<>'' AND type<>'restore_image' AND MAX(updated,started)<? RETURNING id,type,status";
        let closed = s.db.rows(sql, (msg, t, t - stall * 60), |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        for (id, typ, status) in &closed {
            if typ == BACKUP && status == "failed" {
                s.retry_after_disconnect(*id);
            }
        }
        announce(closed.into_iter().map(|c| c.0).collect());
        // Nach einem Abbruch muss niemand 48 Stunden warten
        let sql = "UPDATE jobs SET status='canceled',message='Abbruch angefordert, keine Rückmeldung vom Rettungssystem',finished=?
            WHERE type='restore_image' AND status='running' AND cancel=1 AND MAX(updated,started,created)<? RETURNING id";
        announce(s.db.column(sql, (t, t - stall * 60))?);
    }
    // Rettungssysteme haben 48 Stunden Zeit
    let sql = "UPDATE jobs SET status='failed',message='Wiederherstellung hat sich innerhalb von 48 Stunden nicht gemeldet',finished=?1
        WHERE (status='waiting' AND created<?2) OR (type='restore_image' AND status='running' AND MAX(updated,started,created)<?2) RETURNING id";
    announce(s.db.column(sql, (t, t - 48 * 3600))?);
    s.db.exec("DELETE FROM vm_guest WHERE job_id NOT IN (SELECT id FROM jobs WHERE status='running')", [])?;
    let sql =
        "DELETE FROM restore_tokens WHERE expires<? OR job_id NOT IN (SELECT id FROM jobs WHERE status IN ('queued','waiting','running'))";
    s.db.exec(sql, [t])?;
    let sql = "DELETE FROM replacement_agents WHERE expires<=? OR job_id NOT IN
        (SELECT id FROM jobs WHERE status IN ('running','success') AND cancel=0)";
    s.db.exec(sql, [t])?;
    Ok(())
}

/// Löscht alte Aufträge und Protokolle. Ein Auftrag bleibt, solange es seine
/// Sicherung gibt oder er im Protokoll der Wiederherstellungen steht.
fn prune_history(s: &Server) -> Result<()> {
    crate::machines::prune_vms(s)?;
    let days = s.db.setting_int("keep_jobs_days", 180);
    if days > 0 {
        let sql = "DELETE FROM jobs WHERE status IN ('success','failed','canceled') AND finished>0 AND finished<?
            AND id NOT IN (SELECT job_id FROM snapshots) AND id NOT IN (SELECT job_id FROM restores)";
        s.db.exec(sql, [now() - days * 86400])?;
    }
    let days = s.db.setting_int("keep_audit_days", 730);
    if days > 0 {
        s.db.exec("DELETE FROM audit WHERE time<?", [now() - days * 86400])?;
        s.db.exec("DELETE FROM restores WHERE time<?", [now() - days * 86400])?;
    }
    Ok(())
}

// ---------- Aufbewahrung ----------

type Period<'a> = &'a dyn Fn(&ZonedDateTime) -> String;

/// Welche Sicherungen bleiben. Die neueste steht vorn.
fn kept<'a>(p: &Plan, all: &'a [(String, ZonedDateTime, bool)]) -> HashSet<&'a str> {
    let last = usize::try_from(p.keep_last).unwrap_or(0);
    let mut keep: HashSet<_> = all.iter().enumerate().filter(|(i, x)| *i < last || x.2).map(|(_, x)| &*x.0).collect();
    let week = |z: &ZonedDateTime| {
        let w = z.date().iso_week_date();
        format!("{} {}", w.year(), w.week())
    };
    let rules: [(i64, Period); 3] =
        [(p.keep_daily, &|z| z.date().to_string()), (p.keep_weekly, &week), (p.keep_monthly, &|z| z.strftime("%Y-%m").to_string())];
    for (n, key) in rules {
        let mut seen = HashSet::new();
        for x in all {
            if seen.len() as i64 >= n {
                break;
            }
            if seen.insert(key(&x.1)) {
                keep.insert(&x.0);
            }
        }
    }
    keep
}

impl Server {
    /// Markiert nach einer Sicherung alles als gelöscht, was der Plan nicht
    /// mehr behält.
    pub fn apply_retention(&self, snapshot: &str) -> Result<()> {
        let sql = "SELECT agent_id,plan_id,kind FROM snapshots WHERE id=?";
        let row = self.db.row(sql, [snapshot], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
        let Some((agent, plan, kind)) = row else { return Ok(()) };
        let Some(p) = self.plan(plan)?.filter(|p| p.keep_last + p.keep_daily + p.keep_weekly + p.keep_monthly > 0) else { return Ok(()) };
        let sql = "SELECT id,time,keep FROM snapshots WHERE agent_id=? AND plan_id=? AND kind=? AND deleted=0 ORDER BY time DESC";
        let tz = jiff::tz::TimeZone::system();
        let all = self.db.rows(sql, (&agent, plan, &kind), |r| {
            let time = jiff::Timestamp::from_second(r.get(1)?).unwrap_or_default().to_zoned_datetime(tz.clone());
            Ok((r.get::<_, String>(0)?, time, r.get(2)?))
        })?;
        let keep = kept(&p, &all);
        for (id, ..) in all.iter().filter(|x| !keep.contains(&*x.0)) {
            let sql =
                "UPDATE snapshots SET deleted=1 WHERE id=?1 AND locked_until<=?2 AND NOT EXISTS(SELECT 1 FROM jobs WHERE type='test_vm'
                AND status IN ('queued','running') AND json_extract(params,'$.snapshot_id')=?1)";
            self.db.exec(sql, (id, now()))?;
        }
        Ok(())
    }

    pub fn mark_damaged(&self, snapshot: &str, message: &str) -> Result<()> {
        self.db.exec("UPDATE snapshots SET damaged=1,verified=?,verify_ok=0,verify_msg=? WHERE id=?", (now(), message, snapshot))?;
        Ok(())
    }

    /// Sicherungen eines Speicherorts und ob sie als beschädigt bekannt sind.
    fn stored_snapshots(&self, storage: i64) -> Result<Vec<(Snapshot, bool)>> {
        let sql = "SELECT id,data,damaged FROM snapshots WHERE deleted=0 AND storage_id=?";
        let rows = self.db.rows(sql, [storage], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?)))?;
        rows.into_iter()
            .map(|(id, data, bad)| Ok((serde_json::from_str(&data).with_context(|| format!("Backup {id} nicht lesbar"))?, bad)))
            .collect()
    }
}

// ---------- Bereinigung ----------

struct Cleaning<'a>(&'a Server);

impl Drop for Cleaning<'_> {
    fn drop(&mut self) {
        self.0.cleaning.store(false, SeqCst);
    }
}

/// Entfernt gelöschte Sicherungen endgültig, von einem Speicherort oder (0)
/// von allen. Liefert, wie viele es waren. Ihre Blöcke löscht `clean`.
pub fn forget_deleted(s: &Server, storage: i64) -> Result<usize> {
    let sql = "SELECT id,storage_id FROM snapshots WHERE deleted=1 AND ?1 IN (0,storage_id)";
    let gone = s.db.rows(sql, [storage], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
    for (id, storage) in &gone {
        let name = format!("{id}.json");
        let mut files = vec![s.path(&["snapshots", &name]), s.path(&["cache", &format!("{id}.idx")])];
        files.extend(s.store(*storage).ok().map(|st| st.dir().join("snapshots").join(&name)));
        files.iter().for_each(|f| drop(std::fs::remove_file(f)));
        s.db.exec("DELETE FROM snapshots WHERE id=?", [id])?;
    }
    Ok(gone.len())
}

/// Löscht Blöcke, die keine Sicherung mehr braucht.
pub fn clean(s: &App, by: &str) -> Result<()> {
    {
        // Dieselbe Sperre wie beim Ausgeben von Aufträgen: Danach beginnt
        // keine Sicherung mehr, bis die Bereinigung fertig ist
        let _one = lock(&s.enqueue);
        ensure!(!s.cleaning.swap(true, SeqCst), "Bereinigung läuft bereits");
    }
    let _cleaning = Cleaning(s);
    Task::new(s, 0, CLEAN, &json!({}), by, "", "")?.run(|t| clean_all(s, t, by)).map(drop)
}

fn clean_all(s: &App, t: &Task, by: &str) -> Result<String> {
    let start = now();
    while s
        .db
        .count("SELECT COUNT(*) FROM jobs WHERE type IN ('backup','import_image','import_file','storage_move') AND status='running'", [])?
        > 0
        // Abgebrochen, wird aber gerade noch gespeichert
        || !lock(&s.saving).is_empty()
    {
        ensure!(now() - start < 7200, "Bereinigung übersprungen: Backups laufen seit über 2 Stunden");
        t.progress(0.0, 0, 0, "Wartet auf laufende Backups")?;
        std::thread::sleep(Duration::from_secs(2));
        t.check()?;
    }
    let gone = forget_deleted(s, 0)?;
    let (mut chunks, mut bytes, mut freed, mut errors) = (0, 0, 0, vec![]);
    let all = s.storages()?;
    for (i, st) in all.iter().enumerate() {
        t.check()?;
        t.progress(i as f64 * 100.0 / all.len() as f64, 0, 0, &st.name)?;
        match clean_storage(s, st.id).with_context(|| st.name.clone()) {
            Ok(r) => (chunks, bytes, freed) = (chunks + r.0, bytes + r.1, freed + r.2),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    let mut msg = format!("{gone} Backups entfernt, {} freigegeben, {chunks} Chunks ({}) belegt", human(freed as i64), human(bytes as i64));
    if !errors.is_empty() {
        msg += &format!("; Fehler: {}", errors.join("; "));
    }
    let stats = json!({"chunks": chunks, "bytes": bytes, "freed": freed, "time": now(), "message": msg});
    s.db.set_setting("repo_stats", &stats.to_string())?;
    s.db.audit(by, "gc", &msg);
    ensure!(errors.is_empty(), msg);
    Ok(msg)
}

fn clean_storage(s: &Server, storage: i64) -> Result<(u64, u64, u64)> {
    let store = s.store(storage)?;
    let mut live: HashSet<Id> = HashSet::new();
    for (mut snap, mut damaged) in s.stored_snapshots(storage)? {
        // Einzeln, damit ein unlesbares Laufwerk die anderen nicht verdeckt
        for v in std::mem::take(&mut snap.volumes) {
            let one = Snapshot { volumes: vec![v], ..Snapshot::default() };
            let Err(e) = one.refs(|id| store.get(id), |id| _ = live.insert(id)) else { continue };
            if damaged {
                continue;
            }
            // Nur ein fehlender Block sagt etwas über diese Sicherung. Bei
            // jedem anderen Fehler wird nichts gelöscht.
            if !is_missing(&e) || !store.dir().join("chunks").is_dir() {
                bail!("Backup {} nicht lesbar ({e:#}), nichts gelöscht", snap.id);
            }
            s.mark_damaged(&snap.id, "Bereinigung: Verzeichnisbaum unvollständig, Backup nur teilweise wiederherstellbar")?;
            s.db.audit("Bereinigung", "snapshot_damaged", &format!("{}: {e:#}", snap.id));
            damaged = true;
        }
    }
    // Es läuft keine Sicherung, und bis zum Ende beginnt keine. Was jetzt noch
    // niemand braucht, stammt also nicht aus einer laufenden Übertragung.
    let r = store.compact(&live, SystemTime::now())?;
    save_stats(s, storage, r.chunks, r.bytes, r.freed)?;
    Ok((r.chunks, r.bytes, r.freed))
}

/// Der Baum wird über `Read` gelesen, deshalb steckt der Grund oft in einem
/// Ein-/Ausgabefehler.
fn is_missing(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        let inner = c.downcast_ref::<std::io::Error>().and_then(|e| e.get_ref()).and_then(|e| e.downcast_ref::<Missing>());
        c.is::<Missing>() || inner.is_some()
    })
}

fn save_stats(s: &Server, storage: i64, chunks: u64, bytes: u64, freed: u64) -> Result<()> {
    let v = json!({"time": now(), "chunks": chunks, "bytes": bytes, "freed": freed});
    Ok(s.db.set_setting(&format!("storage_stats:{storage}"), &v.to_string())?)
}

/// Zählt beim Start, was in den Speicherorten liegt.
pub fn update_stats(s: &Server) -> Result<()> {
    let mut total: Value = serde_json::from_str(&s.db.setting("repo_stats", "{}")).unwrap_or(json!({}));
    let (mut chunks, mut bytes) = (0, 0);
    for st in s.storages()? {
        let Ok(store) = s.store(st.id) else { continue };
        let (c, b) = store.stats()?;
        save_stats(s, st.id, c, b, 0)?;
        (chunks, bytes) = (chunks + c, bytes + b);
    }
    (total["chunks"], total["bytes"]) = (json!(chunks), json!(bytes));
    if total["message"].as_str().is_none_or(str::is_empty) {
        total["message"] = json!(format!("{chunks} Chunks ({}) belegt", human(bytes as i64)));
    }
    Ok(s.db.set_setting("repo_stats", &total.to_string())?)
}

// ---------- Integritätsprüfung ----------

/// Entschlüsselt jeden Block und vergleicht seine Prüfsumme.
pub fn scrub(s: &App, by: &str) -> Result<()> {
    let _one = match s.scrubbing.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(p)) => p.into_inner(),
        Err(TryLockError::WouldBlock) => return Ok(()),
    };
    Task::new(s, 0, SCRUB, &json!({}), by, "", "")?.run(|t| scrub_all(s, t, by)).map(drop)
}

fn scrub_all(s: &App, t: &Task, by: &str) -> Result<String> {
    // Die Hälfte der Kerne bleibt für laufende Sicherungen
    let workers = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 8));
    let (mut good, mut bad, mut hit, mut away, mut errors) = (0, 0, 0, 0, vec![]);
    let all = s.storages()?;
    for (i, st) in all.iter().enumerate() {
        let store = match s.store(st.id) {
            Ok(store) => store,
            Err(e) => {
                away += 1;
                errors.push(format!("{e:#}"));
                continue;
            }
        };
        let mut ids = vec![];
        store.walk(|c| {
            ids.push(c.id);
            Ok(())
        })?;
        let (broken, silent, ended, done) = (Mutex::new(vec![]), OnceLock::new(), OnceLock::new(), AtomicUsize::new(0));
        let (end, done, total) = (&ended, &done, ids.len());
        // Nach jedem Block: Pause, Abbruch, Fortschritt
        let step = &|| -> Result<()> {
            t.pass(0)?;
            let n = done.fetch_add(1, Relaxed) + 1;
            if t.due()? {
                let percent = (i as f64 + n as f64 / total as f64) * 100.0 / all.len() as f64;
                t.progress(percent, 0, 0, &format!("{}: {n} von {total} Blöcken", st.name))?;
            }
            Ok(())
        };
        let (store, found, gone, name) = (&*store, &broken, &silent, &st.name);
        std::thread::scope(|threads| {
            for part in ids.chunks(ids.len().div_ceil(workers).max(1)) {
                threads.spawn(move || {
                    for id in part {
                        if gone.get().is_some() || end.get().is_some() {
                            return;
                        }
                        if let Err(e) = step() {
                            _ = end.set(e);
                            return;
                        }
                        match verify_block(store, id) {
                            Ok(Ok(())) => {}
                            // sonst zwischen Auflisten und Prüfen von der Bereinigung gelöscht
                            Ok(Err(e)) if !is_missing(&e) || store.has(id) => lock(found).push((*id, format!("{e:#}"))),
                            Ok(Err(_)) => {}
                            Err(e) => _ = gone.set(format!("{name}: {e:#}")),
                        }
                    }
                });
            }
        });
        // Ist der Speicherort mittendrin verschwunden, wird nichts gekennzeichnet
        if let Some(e) = silent.into_inner() {
            away += 1;
            errors.push(e);
            continue;
        }
        // Abgebrochen: Was bis dahin gefunden wurde, meldet die nächste Prüfung
        if let Some(e) = ended.into_inner() {
            return Err(e);
        }
        let broken = broken.into_inner().unwrap_or_default();
        bad += broken.len();
        good += ids.len() - broken.len();
        if broken.is_empty() {
            continue;
        }
        for (id, e) in &broken {
            if errors.len() < 50 {
                errors.push(e.clone());
            }
            report("Quarantäne", store.quarantine(id));
        }
        hit += damage(s, st.id, store, &broken.iter().map(|b| b.0).collect())?;
        // Laufende Sicherungen könnten sich auf diese Blöcke beziehen
        s.db.set_setting("quarantine_at", &now().to_string())?;
    }
    let mut msg = format!("{} Chunks geprüft, {bad} fehlerhaft", good + bad);
    if bad > 0 {
        msg += &format!(
            " (in Quarantäne verschoben, {hit} Backups betroffen; die nächsten Backups der betroffenen Rechner lesen wieder alle Dateien und laden die Daten neu hoch)"
        );
    }
    if away > 0 {
        msg += &format!(", {away} Speicherorte nicht erreichbar und nicht geprüft");
    }
    let result = json!({"time": now(), "ok": good, "bad": bad, "errors": errors, "message": msg});
    s.db.set_setting("scrub_result", &result.to_string())?;
    s.db.audit(by, "scrub", &msg);
    ensure!(bad == 0 && away == 0, msg);
    Ok(msg)
}

/// Kennzeichnet Sicherungen, die einen der Blöcke brauchen. Sie sind keine
/// Grundlage mehr, die nächste Sicherung liest wieder alles.
fn damage(s: &Server, storage: i64, store: &Store, broken: &HashSet<Id>) -> Result<usize> {
    let mut n = 0;
    for (snap, _) in s.stored_snapshots(storage)? {
        let mut hits = 0;
        let unreadable = snap.refs(|id| store.get(id), |id| hits += usize::from(broken.contains(&id))).is_err();
        if hits > 0 || unreadable {
            n += 1;
            let hits = hits.max(1);
            s.mark_damaged(
                &snap.id,
                &format!("Integritätsprüfung: {hits} beschädigte Datenblöcke, Backup nur teilweise wiederherstellbar"),
            )?;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: &str) -> ZonedDateTime {
        format!("{t}[Europe/Berlin]").parse().unwrap()
    }

    #[test]
    fn time_of_day() {
        let (a, b) = (at("2026-12-22T03:29:50"), at("2026-12-22T03:30:20"));
        assert!(crossed(&a, &b, "03:30") && !crossed(&a, &b, "03:31") && !crossed(&a, &b, "") && !crossed(&b, &b, "03:30"));
        // nach einer Pause über Mitternacht
        assert!(crossed(&at("2026-12-20T12:00:00"), &at("2026-12-22T01:00:00"), "03:30"));
        assert!(!crossed(&at("2026-12-22T00:10:00"), &at("2026-12-22T01:00:00"), "23:55"));
        for bad in ["3.30", "3:5", "24:00", "x:30", "-1:30"] {
            assert!(clock(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn retention() {
        let days = ["22T22", "22T12", "21T22", "20T22", "14T22", "07T22"];
        let mut all: Vec<_> = days.iter().map(|d| (d.to_string(), at(&format!("2026-12-{d}:00:00")), false)).collect();
        all.push(("alt".into(), at("2026-10-01T22:00:00"), true));
        all.push(("nov".into(), at("2026-11-30T22:00:00"), false));
        all.sort_by(|a, b| b.1.cmp(&a.1));
        let check = |last, daily, weekly, monthly, want: &[&str]| {
            let p = Plan { keep_last: last, keep_daily: daily, keep_weekly: weekly, keep_monthly: monthly, ..Plan::default() };
            assert_eq!(kept(&p, &all), want.iter().copied().chain(["alt"]).collect());
        };
        check(1, 0, 0, 0, &["22T22"]);
        check(0, 2, 0, 0, &["22T22", "21T22"]);
        check(0, 0, 3, 0, &["22T22", "20T22", "07T22"]);
        check(0, 0, 0, 2, &["22T22", "nov"]);
        check(2, 1, 0, 0, &["22T22", "22T12"]);
    }
}
