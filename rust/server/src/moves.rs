//! Verschiebt die Sicherungen eines Plans an einen anderen Speicherort. Plan 0
//! steht für Sicherungen ohne Plan.

use crate::auth::User;
use crate::http::{App, Code, Reply, Req, fail, json};
use crate::jobs::{space, storage_full};
use crate::state::{human, lock};
use crate::tasks::{Task, background};
use anyhow::{Context, Result, anyhow, ensure};
use bastion_core::model::Snapshot;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashSet;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

/// Solange das gilt, beginnen für den Plan keine Sicherungen.
struct Moving(App, i64);

impl Drop for Moving {
    fn drop(&mut self) {
        lock(&self.0.moving).remove(&self.1);
    }
}

pub fn start(s: &App, plan: i64, to: i64, by: &str) -> Result<i64> {
    s.store(to)?;
    // Unter dieser Sperre beginnt weder eine Sicherung noch die Bereinigung
    let _one = lock(&s.enqueue);
    ensure!(!s.cleaning.load(SeqCst), "Die Bereinigung läuft gerade. Bitte später noch einmal versuchen.");
    ensure!(lock(&s.moving).insert(plan), "die Backups dieses Plans werden bereits verschoben");
    let moving = Moving(s.clone(), plan);
    let task = Task::new(s, plan, "storage_move", &json!({"to": to}), by, "warte auf laufende Backups", "")?;
    Ok(task.start(move |t| run(&moving.0, t, plan, to)))
}

fn run(s: &App, t: &Task, plan: i64, to: i64) -> Result<String> {
    let of_plan = if plan == 0 { "(?1=0 AND (plan_id=0 OR plan_id NOT IN (SELECT id FROM plans)))" } else { "plan_id=?1" };
    let begin = Instant::now();
    while s.db.count(&format!("SELECT COUNT(*) FROM jobs WHERE type='backup' AND status='running' AND {of_plan}"), [plan])? > 0 {
        ensure!(begin.elapsed() < Duration::from_secs(7200), "Verschieben abgebrochen: ein Backup des Plans läuft noch");
        t.check()?;
        std::thread::sleep(Duration::from_secs(1));
    }
    let (dst, name) = (s.store(to)?, s.storage(to)?.name);
    let sql = format!("SELECT id,data,storage_id FROM snapshots WHERE {of_plan} AND deleted=0 AND storage_id<>?2 ORDER BY time");
    let all = s.db.rows(&sql, [plan, to], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?;
    if all.is_empty() {
        return Ok("Keine Backups zu verschieben".into());
    }
    t.log(&format!("Verschiebe {} Backups nach {name}", all.len()))?;
    let (begin, mut chunks, mut bytes) = (Instant::now(), 0, 0);
    for (i, (id, data, from)) in all.iter().enumerate() {
        let moved = || format!("{i} von {} Backups verschoben", all.len());
        let src = s.store(*from).context("Quelle nicht verfügbar").with_context(moved)?;
        let snap: Snapshot = serde_json::from_str(data).with_context(|| format!("Backup {id} nicht lesbar"))?;
        let mut ids = HashSet::new();
        snap.refs(|c| src.get(c), |c| _ = ids.insert(c)).with_context(|| format!("Backup {id} unvollständig"))?;
        for (n, c) in src.in_order(ids.iter().copied()).iter().enumerate() {
            if let Some((free, reserve)) = space(dst.dir()).filter(|(f, r)| f <= r) {
                return Err(anyhow!(storage_full(free, reserve))).with_context(moved);
            }
            let copied = src.copy_to(&dst, c)?;
            bytes += copied as i64;
            dst.verify(c)?;
            chunks += 1;
            t.pass(copied).with_context(moved)?;
            if t.due().with_context(moved)? {
                let percent = (i as f64 + n as f64 / ids.len() as f64) * 100.0 / all.len() as f64;
                t.progress(percent, bytes, chunks, &format!("Backup {} von {}, {} kopiert", i + 1, all.len(), human(bytes)))?;
            }
        }
        // Erst wenn alles geprüft auf der Platte liegt, gilt der neue Ort
        dst.flush().context("Ziel-Speicherort")?;
        s.save_snapshot_file(dst.dir(), id, data);
        s.db.exec("UPDATE snapshots SET storage_id=? WHERE id=?", (to, id))?;
        t.log(&format!("Backup {id} verschoben ({} Blöcke)", ids.len()))?;
    }
    t.progress(99.0, bytes, chunks, "")?;
    background(s, "Belegung zählen", |s| crate::schedule::update_stats(s));
    Ok(format!(
        "{} Backups nach {name} verschoben, {} kopiert in {} s. Der alte Speicherort wird bei der nächsten Bereinigung freigegeben.",
        all.len(),
        human(bytes),
        begin.elapsed().as_secs()
    ))
}

pub fn plan(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct To {
        to: i64,
    }
    let id = r.id();
    let to = if id == 0 {
        match r.json::<To>() {
            Ok(q) if q.to != 0 => q.to,
            _ => return fail(400, "Ziel-Speicherort angeben"),
        }
    } else if s.plan(id)?.is_some() {
        s.plan_storage(id)?
    } else {
        return fail(404, "Plan nicht gefunden");
    };
    let job = start(s, id, to, &u.name).code(409)?;
    s.db.audit(&u.name, "plan_move", &id.to_string());
    json(&json!({"job_id": job}))
}
