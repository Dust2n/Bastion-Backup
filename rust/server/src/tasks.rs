//! Aufträge, die der Server selbst ausführt, zum Beispiel ein Export.

use crate::db::now;
use crate::http::App;
use crate::jobs::local;
use crate::state::{Server, human};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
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
}

impl Task {
    /// Legt den Auftrag an. Er gilt sofort als laufend.
    pub fn new(s: &App, plan: i64, typ: &str, params: &Value, by: &str, message: &str, snapshot: &str) -> Result<Self> {
        let sql = "INSERT INTO jobs(agent_id,plan_id,type,params,status,created,started,created_by,message,snapshot_id)
            VALUES('',?,?,?,'running',?,?,?,?,?)";
        let id = s.db.insert(sql, (plan, typ, params.to_string(), now(), now(), by, message, snapshot))?;
        s.publish_job(id);
        Ok(Self { s: s.clone(), id, last: Mutex::new(Instant::now()) })
    }

    pub fn log(&self, line: &str) -> Result<()> {
        self.s.append_log(self.id, &[format!("{} {line}", local(now(), "%H:%M:%S"))])
    }

    /// Endet mit einem Fehler, wenn jemand den Auftrag abgebrochen hat.
    pub fn check(&self) -> Result<()> {
        if self.s.stopping() {
            bail!("Server wurde beendet");
        }
        if self.s.db.get("SELECT cancel FROM jobs WHERE id=?", [self.id])?.unwrap_or(true) {
            bail!(Canceled);
        }
        Ok(())
    }

    /// Alle zwei Sekunden `true`. Prüft dann auch auf Abbruch.
    pub fn due(&self) -> Result<bool> {
        let mut last = crate::state::lock(&self.last);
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
            eprintln!("{e:#}");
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
            eprintln!("{what}: {e:#}");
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
                eprintln!("{}: {e:#}", f.display());
            }
        }
    }
}
