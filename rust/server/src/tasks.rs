//! Aufträge, die der Server selbst ausführt, zum Beispiel ein Export.

use crate::db::now;
use crate::http::App;
use crate::jobs::local;
use crate::state::{Server, human, lock};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread::sleep;
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Canceled;

impl std::fmt::Display for Canceled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Abgebrochen")
    }
}

impl std::error::Error for Canceled {}

pub struct Task {
    s: App,
    pub id: i64,
    last: Mutex<Instant>,
    flow: Mutex<Flow>,
    /// Stand bei `step`.
    done: AtomicU64,
}

/// Pause und Bandbreite, zuletzt gelesen bei `asked`.
struct Flow {
    asked: Instant,
    paused: bool,
    kbps: i64,
    /// Ab hier ist die Bandbreite wieder frei.
    next: Instant,
}

impl Task {
    /// Legt den Auftrag an. Er gilt sofort als laufend.
    pub fn new(s: &App, plan: i64, typ: &str, params: &Value, by: &str, message: &str, snapshot: &str) -> Result<Self> {
        let sql = "INSERT INTO jobs(agent_id,plan_id,type,params,status,created,started,created_by,message,snapshot_id,control)
            VALUES('',?,?,?,'running',?,?,?,?,?,1)";
        let id = s.db.insert(sql, (plan, typ, params.to_string(), now(), now(), by, message, snapshot))?;
        s.publish_job(id);
        let t = Instant::now();
        let flow = Mutex::new(Flow { asked: t, paused: false, kbps: 0, next: t });
        Ok(Self { s: s.clone(), id, last: Mutex::new(t), flow, done: AtomicU64::new(0) })
    }

    pub fn log(&self, line: &str) -> Result<()> {
        self.s.append_log(self.id, &[format!("{} {line}", local(now(), "%H:%M:%S"))])
    }

    /// Endet mit einem Fehler, wenn jemand den Auftrag abgebrochen hat.
    pub fn check(&self) -> Result<()> {
        if self.s.stopping() {
            bail!("Server wurde beendet");
        }
        let row = |r: &rusqlite::Row| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?, r.get::<_, i64>(2)?));
        let found = self.s.db.row("SELECT cancel,paused,kbps FROM jobs WHERE id=?", [self.id], row)?;
        let Some((false, paused, kbps)) = found else { bail!(Canceled) };
        let mut f = lock(&self.flow);
        let (was, now) = (f.paused, Instant::now());
        if f.kbps != kbps {
            f.next = now;
        }
        (f.asked, f.paused, f.kbps) = (now, paused, kbps);
        drop(f);
        if was != paused {
            self.log(if paused { "Pausiert" } else { "Fortgesetzt" })?;
        }
        Ok(())
    }

    /// Nach jeder Übertragung von `n` Bytes: wartet, solange der Auftrag
    /// pausiert ist und bis die Bandbreite wieder reicht.
    pub fn pass(&self, n: u64) -> Result<()> {
        const STEP: Duration = Duration::from_millis(200);
        let ask = || -> Result<(bool, i64)> {
            if lock(&self.flow).asked.elapsed() > Duration::from_millis(300) {
                self.check()?;
            }
            let f = lock(&self.flow);
            Ok((f.paused, f.kbps))
        };
        let (mut paused, mut kbps) = ask()?;
        let until = {
            let mut f = lock(&self.flow);
            let at = f.next.max(Instant::now());
            f.next = if kbps > 0 { at + Duration::from_secs_f64(n as f64 / (kbps as f64 * 1024.0)) } else { at };
            f.next
        };
        // Eine neue Grenze gilt sofort
        let planned = kbps;
        while paused || (kbps > 0 && kbps == planned && Instant::now() < until) {
            sleep(if paused { STEP } else { STEP.min(until - Instant::now().min(until)) });
            (paused, kbps) = ask()?;
        }
        Ok(())
    }

    /// Alle zwei Sekunden `true`. Prüft dann auch auf Abbruch.
    pub fn due(&self) -> Result<bool> {
        let mut last = lock(&self.last);
        if last.elapsed() < Duration::from_secs(2) {
            return Ok(false);
        }
        *last = Instant::now();
        drop(last);
        self.check()?;
        Ok(true)
    }

    pub fn progress(&self, percent: f64, bytes: i64, files: i64, message: &str) -> Result<()> {
        let sql = "UPDATE jobs SET percent=?,bytes=?,files=?,message=?,updated=? WHERE id=?";
        self.s.db.exec(sql, (percent.clamp(0.0, 99.0), bytes, files, message, now(), self.id))?;
        if bytes > 0 {
            self.s.speeds.track(self.id, bytes);
        }
        self.s.publish_job(self.id);
        Ok(())
    }

    /// Fortschritt einer Übertragung.
    pub fn step(&self, done: u64, total: u64) -> Result<()> {
        self.pass(done.saturating_sub(self.done.swap(done, Relaxed)))?;
        if self.due()? {
            let percent = if total > 0 { done as f64 * 100.0 / total as f64 } else { 0.0 };
            self.progress(percent, done as i64, 0, &format!("{} übertragen", human(done as i64)))?;
        }
        Ok(())
    }

    /// Führt `f` aus und trägt das Ergebnis ein.
    pub fn run(self, f: impl FnOnce(&Self) -> Result<String>) -> Result<String> {
        let r = catch_unwind(AssertUnwindSafe(|| f(&self))).unwrap_or_else(|_| Err(anyhow::anyhow!("interner Fehler")));
        let (status, message) = match &r {
            Ok(m) => ("success", m.clone()),
            Err(e) if e.is::<Canceled>() => ("canceled", format!("{e:#}")),
            Err(e) => ("failed", format!("{e:#}")),
        };
        let end = || -> Result<()> {
            self.log(&message)?;
            let sql =
                "UPDATE jobs SET status=?1,message=?2,finished=?3,percent=CASE WHEN ?1='success' THEN 100 ELSE percent END WHERE id=?4";
            self.s.db.exec(sql, (status, &message, now(), self.id))?;
            Ok(())
        };
        if let Err(e) = end().with_context(|| format!("Auftrag {}", self.id)) {
            log!("{e:#}");
        }
        self.s.speeds.forget(self.id);
        self.s.publish_job(self.id);
        if status == "failed" {
            crate::mail::failed(&self.s, vec![self.id]);
        }
        r
    }

    /// Wie `run`, im Hintergrund.
    pub fn start(self, f: impl FnOnce(&Self) -> Result<String> + Send + 'static) -> i64 {
        let id = self.id;
        std::thread::spawn(move || drop(self.run(f)));
        id
    }
}

/// Startet etwas im Hintergrund und meldet nur den Fehler.
pub fn background(s: &App, what: &'static str, f: impl FnOnce(&App) -> Result<()> + Send + 'static) {
    let s = s.clone();
    std::thread::spawn(move || {
        if let Err(e) = f(&s) {
            log!("{what}: {e:#}");
        }
    });
}

impl Server {
    /// Schreibt die Beschreibung einer Sicherung auch als Datei, damit sich der
    /// Speicherort ohne Datenbank lesen lässt.
    pub fn save_snapshot_file(&self, dir: &std::path::Path, id: &str, data: &str) {
        let name = format!("{id}.json");
        for f in [self.path(&["snapshots", &name]), dir.join("snapshots").join(&name)] {
            if let Err(e) = bastion_core::store::write_durable(&f, data.as_bytes()) {
                log!("{}: {e:#}", f.display());
            }
        }
    }
}
