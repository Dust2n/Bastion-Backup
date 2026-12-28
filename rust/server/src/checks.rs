//! Liest die gespeicherten Daten zur Probe.
//!
//! Jede Nacht kommt ein Teil der Packs dran, die am längsten nicht geprüften
//! zuerst. So wird jeder Block einmal in `check_days` gelesen, egal wie viele
//! Sicherungen ihn brauchen. Backups und Wiederherstellungen gehen vor.

use crate::db::now;
use crate::http::App;
use crate::jobs::SCRUB;
use crate::schedule::is_missing;
use crate::snapshots::{Away, verify_block};
use crate::state::{Server, Storage, human, lock};
use crate::tasks::Task;
use anyhow::{Context, Result, ensure};
use bastion_core::model::Id;
use bastion_core::store::{PackInfo, Store};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, SystemTime};

const DAY: i64 = 86400;

/// Immer nur eine: Sie liest sehr viele Daten.
fn alone(s: &Server) -> Option<MutexGuard<'_, ()>> {
    match s.scrubbing.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Prüft den gesamten Speicher.
pub fn scrub(s: &App, by: &str) -> Result<()> {
    let Some(_one) = alone(s) else { return Ok(()) };
    Task::new(s, 0, SCRUB, &json!({}), by, "", "")?.run(|t| everything(s, t, by)).map(drop)
}

/// Prüft bis `end` den Teil, der heute dran ist.
pub fn nightly(s: &App, end: i64) -> Result<()> {
    let days = s.db.setting_int("check_days", 90);
    let Some(_one) = alone(s).filter(|_| days > 0) else { return Ok(()) };
    Task::new(s, 0, SCRUB, &json!({"part": true}), "Zeitplan", "", "")?.run(|t| share(s, t, days, end)).map(drop)
}

#[derive(Default)]
struct Found {
    blocks: usize,
    bad: usize,
    /// Betroffene Sicherungen.
    hit: usize,
    away: usize,
    errors: Vec<String>,
}

impl Found {
    fn gone(&mut self, e: &anyhow::Error) {
        self.away += 1;
        self.errors.push(format!("{e:#}"));
    }

    /// Sortiert beschädigte Blöcke aus und kennzeichnet, was sie braucht.
    fn add(&mut self, s: &Server, storage: i64, store: &Store, blocks: usize, broken: &[(Id, String)]) -> Result<()> {
        self.blocks += blocks;
        self.bad += broken.len();
        if broken.is_empty() {
            return Ok(());
        }
        for (id, e) in broken {
            if self.errors.len() < 50 {
                self.errors.push(e.clone());
            }
            if let Err(e) = store.quarantine(id) {
                log!("Quarantäne: {e:#}");
            }
        }
        self.hit += damage(s, storage, store, &broken.iter().map(|b| b.0).collect())?;
        // Laufende Sicherungen könnten sich auf diese Blöcke beziehen
        s.db.set_setting("quarantine_at", &now().to_string())?;
        Ok(())
    }

    fn result(self, s: &Server, what: String) -> Result<String> {
        let mut msg = format!("{what}, {} fehlerhaft", self.bad);
        if self.bad > 0 {
            msg += &format!(
                " (in Quarantäne verschoben, {} Backups betroffen; die nächsten Backups der betroffenen Rechner lesen wieder alle Dateien und laden die Daten neu hoch)",
                self.hit
            );
        }
        if self.away > 0 {
            msg += &format!(", {} Speicherorte nicht erreichbar und nicht geprüft", self.away);
        }
        let result = json!({"time": now(), "ok": self.blocks - self.bad, "bad": self.bad, "errors": self.errors, "message": msg});
        s.db.set_setting("scrub_result", &result.to_string())?;
        ensure!(self.bad == 0 && self.away == 0, msg);
        Ok(msg)
    }
}

/// Entschlüsselt jeden Block und vergleicht seine Prüfsumme, in der
/// Reihenfolge von `ids`. Ruft nach jedem `step` auf.
fn examine(store: &Store, ids: &[Id], workers: usize, step: &(dyn Fn() -> Result<()> + Sync)) -> Result<Vec<(Id, String)>> {
    let (broken, end, next) = (Mutex::new(vec![]), OnceLock::new(), AtomicUsize::new(0));
    std::thread::scope(|threads| {
        for _ in 0..workers {
            threads.spawn(|| {
                while end.get().is_none()
                    && let Some(id) = ids.get(next.fetch_add(1, Relaxed))
                {
                    match verify_block(store, id) {
                        Ok(Ok(())) => {}
                        // sonst zwischen Auflisten und Prüfen von der Bereinigung gelöscht
                        Ok(Err(e)) if !is_missing(&e) || store.has(id) => lock(&broken).push((*id, format!("{e:#}"))),
                        Ok(Err(_)) => {}
                        Err(e) => _ = end.set(e),
                    }
                    if let Err(e) = step() {
                        _ = end.set(e);
                    }
                }
            });
        }
    });
    // Abgebrochen oder Speicherort verschwunden: Gekennzeichnet wird nichts
    end.into_inner().map_or_else(|| Ok(broken.into_inner().unwrap_or_default()), Err)
}

fn everything(s: &App, t: &Task, by: &str) -> Result<String> {
    // Die Hälfte der Kerne bleibt für laufende Sicherungen
    let workers = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 8));
    let mut found = Found::default();
    let all = s.storages()?;
    for (i, st) in all.iter().enumerate() {
        let store = match s.store(st.id) {
            Ok(store) => store,
            Err(e) => {
                found.gone(&e);
                continue;
            }
        };
        let packs = store.packs();
        let mut ids = vec![];
        store.walk(|c| {
            ids.push(c.id);
            Ok(())
        })?;
        let (ids, done) = (store.in_order(ids), AtomicUsize::new(0));
        let total = ids.len();
        // Nach jedem Block: Pause, Abbruch, Fortschritt
        let step = || -> Result<()> {
            t.pass(0)?;
            let n = done.fetch_add(1, Relaxed) + 1;
            if t.due()? {
                let percent = (i as f64 + n as f64 / total as f64) * 100.0 / all.len() as f64;
                t.progress(percent, 0, 0, &format!("{}: {n} von {total} Blöcken", st.name))?;
            }
            Ok(())
        };
        match examine(&store, &ids, workers, &step) {
            Ok(broken) => found.add(s, st.id, &store, total, &broken)?,
            Err(e) if e.is::<Away>() => {
                found.gone(&e.context(st.name.clone()));
                continue;
            }
            Err(e) => return Err(e),
        }
        remember(s, st.id, packs.iter().map(|p| &*p.name))?;
    }
    let what = format!("{} Chunks geprüft", found.blocks);
    let r = found.result(s, what);
    s.db.audit(by, "scrub", &r.as_ref().map_or_else(|e| format!("{e:#}"), Clone::clone));
    r
}

// ---------- Jede Nacht ein Teil ----------

struct Due {
    name: String,
    size: u64,
    /// Zuletzt geprüft, sonst geschrieben.
    seen: i64,
}

/// Was heute dran ist: der Anteil eines Tages, die ältesten zuerst. Ist etwas
/// überfällig, etwa nach einer Pause des Servers, bis zum Vierfachen.
fn choose(all: &mut [Due], days: i64, now: i64) -> usize {
    all.sort_by(|a, b| (a.seen, &a.name).cmp(&(b.seen, &b.name)));
    let quota = all.iter().map(|p| p.size).sum::<u64>() / days.max(1).unsigned_abs();
    let quota = quota.max(1);
    let mut taken = 0;
    all.iter()
        .take_while(|p| {
            let go = taken < quota || (p.seen < now - days * DAY && taken < 4 * quota);
            taken += p.size;
            go
        })
        .count()
}

fn share(s: &App, t: &Task, days: i64, end: i64) -> Result<String> {
    let mut found = Found::default();
    let (mut bytes, mut late) = (0, 0);
    // Sicherungen von vor dieser Prüfung und eingelesene
    for id in s.db.column::<String>("SELECT id FROM snapshots WHERE deleted=0 AND verified=0 ORDER BY time DESC", [])? {
        if !free(s, t, end)? {
            break;
        }
        match s.look_over(&id) {
            Err(e) if !e.is::<Away>() => return Err(e),
            _ => {}
        }
    }
    let all = s.storages()?;
    for (i, st) in all.iter().enumerate() {
        let r = part(s, t, st, days, end, &mut found, &mut |read, of| {
            let percent = (i as f64 + read as f64 / of.max(1) as f64) * 100.0 / all.len() as f64;
            t.progress(percent, 0, 0, &format!("{}: {} von {}", st.name, human(read as i64), human(of as i64)))
        });
        match r {
            Ok((read, rest)) => (bytes, late) = (bytes + read, late + rest),
            Err(e) if e.is::<Away>() => found.gone(&e.context(st.name.clone())),
            Err(e) => return Err(e),
        }
    }
    let mut what = format!("{} geprüft", human(bytes as i64));
    if late > 0 {
        what += &format!(", weitere {} länger als {days} Tage nicht", human(late as i64));
    }
    let bad = found.bad > 0;
    let r = found.result(s, what);
    if let Err(e) = r.as_ref().map_err(|e| format!("{e:#}"))
        && bad
    {
        s.db.audit("Zeitplan", "scrub", &e);
    }
    r
}

/// Liefert, wie viel gelesen wurde und wie viel noch überfällig ist.
fn part(
    s: &App,
    t: &Task,
    st: &Storage,
    days: i64,
    end: i64,
    found: &mut Found,
    progress: &mut dyn FnMut(u64, u64) -> Result<()>,
) -> Result<(u64, u64)> {
    let store = s.store(st.id).context(Away)?;
    let mut all = known(s, st.id, store.packs())?;
    let n = choose(&mut all, days, now());
    let ids = store.blocks_in(&all[..n].iter().map(|p| p.name.clone()).collect());
    let (of, mut read, mut done) = (all[..n].iter().map(|p| p.size).sum(), 0, 0);
    for p in &all[..n] {
        if !free(s, t, end)? {
            break;
        }
        let ids = ids.get(&p.name).map_or(&[][..], |ids| ids);
        // Ein Leser: Die Platte liest der Reihe nach, der Rest bleibt frei
        let broken = examine(&store, ids, 1, &|| t.pass(0))?;
        found.add(s, st.id, &store, ids.len(), &broken)?;
        remember(s, st.id, [&*p.name])?;
        (read, done) = (read + p.size, done + 1);
        if t.due()? {
            progress(read, of)?;
        }
    }
    let late = all[done..].iter().filter(|p| p.seen < now() - days * DAY).map(|p| p.size).sum();
    Ok((read, late))
}

/// Wartet, bis nichts Wichtigeres läuft. `false`: Die Zeit ist um.
fn free(s: &App, t: &Task, end: i64) -> Result<bool> {
    let sql =
        "SELECT COUNT(*) FROM jobs WHERE status='running' AND type IN ('backup','restore_files','restore_image','restore_vm','test_vm',
        'import_image','import_file','export_file','storage_move','storage_clean','verify')";
    let mut told = false;
    loop {
        t.pass(0)?;
        if now() >= end {
            return Ok(false);
        }
        if s.db.count(sql, [])? == 0 && lock(&s.saving).is_empty() {
            return Ok(true);
        }
        if !told {
            t.progress(0.0, 0, 0, "Wartet auf laufende Aufträge")?;
            told = true;
        }
        std::thread::sleep(Duration::from_secs(2));
        t.check()?;
    }
}

/// Verbindet die Packs mit ihrer letzten Prüfung und vergisst gelöschte.
fn known(s: &Server, storage: i64, packs: Vec<PackInfo>) -> Result<Vec<Due>> {
    let sql = "SELECT pack,time FROM pack_checks WHERE storage_id=?";
    let mut seen: HashMap<String, i64> = s.db.rows(sql, [storage], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
    let written = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let all =
        packs.into_iter().map(|p| Due { seen: seen.remove(&p.name).unwrap_or_else(|| written(p.written)), name: p.name, size: p.size });
    let all = all.collect();
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    for gone in seen.keys() {
        tx.execute("DELETE FROM pack_checks WHERE storage_id=? AND pack=?", (storage, gone))?;
    }
    tx.commit()?;
    Ok(all)
}

fn remember<'a>(s: &Server, storage: i64, packs: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    for p in packs {
        tx.execute("INSERT OR REPLACE INTO pack_checks(storage_id,pack,time) VALUES(?,?,?)", (storage, p, now()))?;
    }
    Ok(tx.commit()?)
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

    #[test]
    fn share_of_a_night() {
        let now = 1000 * DAY;
        let packs = |ages: &[i64]| ages.iter().map(|d| Due { name: format!("{d}"), size: 10, seen: now - d * DAY }).collect::<Vec<_>>();
        let run = |ages: &[i64], days| {
            let mut all = packs(ages);
            let n = choose(&mut all, days, now);
            all[..n].iter().map(|p| p.name.parse().unwrap()).collect::<Vec<i64>>()
        };
        // 90 Packs in 90 Tagen
        assert_eq!(run(&(0..90).collect::<Vec<_>>(), 90), [89]);
        // Nach langer Pause mehr, aber nicht alles auf einmal
        assert_eq!(run(&(200..290).collect::<Vec<_>>(), 90).len(), 4);
        // Kleine Speicher: wenigstens eines
        assert_eq!(run(&[1, 5, 3], 90), [5]);
        assert!(run(&[], 90).is_empty());
    }
}
