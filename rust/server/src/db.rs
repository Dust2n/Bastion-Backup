//! Datenbank. Sie übernimmt die der Go-Version 0.7.0.

use anyhow::{Context, Result};
use rusqlite::functions::FunctionFlags;
use rusqlite::types::FromSql;
use rusqlite::{Connection, OptionalExtension, Params, Row, TransactionBehavior};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

const SCHEMA: &str = include_str!("schema.sql");

/// Spalten, die nach der ersten Version dazukamen.
const COLUMNS: &[(&str, &str, &str)] = &[
    ("boot_rules", "recovery_switch", "TEXT NOT NULL DEFAULT ''"),
    ("boot_rules", "recovery_vlan", "INTEGER NOT NULL DEFAULT 0"),
    ("plans", "storage_id", "INTEGER DEFAULT 0"),
    ("agents", "hardware", "TEXT DEFAULT ''"),
    ("restores", "source_info", "TEXT DEFAULT '{}'"),
    ("agents", "machine_id", "TEXT DEFAULT ''"),
    ("agents", "clone_of", "TEXT DEFAULT ''"),
    ("agents", "clone_seen", "INTEGER DEFAULT 0"),
    ("agents", "clone_info", "TEXT DEFAULT ''"),
    ("agents", "restore_job", "INTEGER DEFAULT 0"),
    ("agents", "imported", "INTEGER DEFAULT 0"),
    ("snapshots", "storage_id", "INTEGER DEFAULT 0"),
    ("rollouts", "attempts", "INTEGER DEFAULT 0"),
    ("rollouts", "next_try", "INTEGER DEFAULT 0"),
    ("agents", "removed", "INTEGER DEFAULT 0"),
    ("snapshots", "verified", "INTEGER DEFAULT 0"),
    ("snapshots", "verify_ok", "INTEGER DEFAULT 0"),
    ("snapshots", "verify_msg", "TEXT DEFAULT ''"),
    ("snapshots", "note", "TEXT NOT NULL DEFAULT ''"),
    ("snapshots", "job_id", "INTEGER DEFAULT 0"),
    ("snapshots", "damaged", "INTEGER DEFAULT 0"),
    ("agents", "replaces", "TEXT DEFAULT ''"),
    ("jobs", "retry_of", "INTEGER DEFAULT 0"),
    ("jobs", "retry_attempt", "INTEGER DEFAULT 0"),
    ("jobs", "not_before", "INTEGER DEFAULT 0"),
    ("jobs", "updated", "INTEGER DEFAULT 0"),
    ("jobs", "storage_id", "INTEGER DEFAULT 0"),
    // Pausieren und bremsen: kann es der Agent, ist es an, welche Grenze (-1: die des Plans)
    ("jobs", "control", "INTEGER NOT NULL DEFAULT 0"),
    ("jobs", "paused", "INTEGER NOT NULL DEFAULT 0"),
    // Seit wann ein Konto Administrator ist, wenn es das erst später wurde
    ("users", "admin_since", "INTEGER NOT NULL DEFAULT 0"),
    ("rollouts", "unverified", "INTEGER NOT NULL DEFAULT 0"),
    ("jobs", "kbps", "INTEGER NOT NULL DEFAULT -1"),
    ("agents", "vm_target", "TEXT DEFAULT ''"),
    ("agents", "machine_type", "TEXT NOT NULL DEFAULT ''"),
    ("plans", "skip_volumes", "TEXT DEFAULT '[]'"),
    ("agents", "proxy", "TEXT NOT NULL DEFAULT ''"),
    ("agents", "remote", "TEXT NOT NULL DEFAULT ''"),
    ("agents", "remote_secret", "BLOB"),
    ("agents", "sid", "TEXT NOT NULL DEFAULT ''"),
    ("snapshots", "locked_until", "INTEGER NOT NULL DEFAULT 0"),
    ("users", "source", "TEXT NOT NULL DEFAULT ''"),
    ("users", "sid", "TEXT NOT NULL DEFAULT ''"),
    ("sessions", "seen", "INTEGER NOT NULL DEFAULT 0"),
    ("sessions", "web", "INTEGER NOT NULL DEFAULT 0"),
];

const LATER: &[&str] = &[
    "CREATE UNIQUE INDEX IF NOT EXISTS jobs_retry ON jobs(retry_of) WHERE retry_of>0",
    "CREATE INDEX IF NOT EXISTS snapshots_job ON snapshots(job_id)",
    "CREATE INDEX IF NOT EXISTS restore_tokens_job ON restore_tokens(job_id)",
    "CREATE INDEX IF NOT EXISTS jobs_status ON jobs(status, type)",
    "CREATE INDEX IF NOT EXISTS jobs_type ON jobs(type, status, finished)",
    "CREATE INDEX IF NOT EXISTS jobs_agent_type ON jobs(agent_id, type)",
    "CREATE INDEX IF NOT EXISTS snapshots_live ON snapshots(agent_id, time, deleted, kind, bytes)",
    "CREATE INDEX IF NOT EXISTS snapshots_time ON snapshots(time, new_bytes)",
    "UPDATE jobs SET message='Wartet auf Rettungsmedium' WHERE type='restore_image' AND message LIKE 'Wartet auf Rettungsmedium (Code %'",
    // Bis 0.8.0+rc9 galt ein Backup als fehlerhaft, wenn bei der Prüfung nur sein Speicherort fehlte
    "UPDATE snapshots SET verified=0,verify_msg='' WHERE verify_ok=0 AND damaged=0 AND verify_msg LIKE 'Speicherort nicht verfügbar%'",
    // Bis 0.8.0+rc24 galt winload.efi als harte Verknüpfung (Windows 11 25H2, Server 2025) als fehlend
    "UPDATE snapshots SET verified=0,verify_msg='' WHERE verify_ok=0 AND damaged=0
     AND verify_msg='Windows-Startdateien fehlen im Backup: windows/system32/winload.efi'",
    // Bis 0.8.0+rc21 las die Prüfung jede Woche das neueste Backup jedes Rechners ganz
    "INSERT OR IGNORE INTO settings(key,value) SELECT 'check_days','0' FROM settings WHERE key='verify_days' AND value='0'",
    "DELETE FROM settings WHERE key IN ('verify_days','scrub_time')",
    // Ein Neustart beendet, was auf dem Server lief.
    "UPDATE rollouts SET status='waiting',message='Server wurde neu gestartet, neuer Versuch',next_try=0 WHERE status IN ('queued','running')",
    "UPDATE jobs SET status='failed',message='Server wurde neu gestartet',finished=unixepoch()
     WHERE type IN ('verify','rescue_build','storage_move','export_file','import_file','storage_clean','storage_check') AND status='running'",
];

pub fn now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Offene Verbindungen. Lesen geht gleichzeitig, beim Schreiben wartet SQLite.
pub struct Db {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
}

pub struct Conn<'a> {
    db: &'a Db,
    c: Option<Connection>,
}

impl Deref for Conn<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.c.as_ref().expect("bis zum Ende vorhanden")
    }
}

impl DerefMut for Conn<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.c.as_mut().expect("bis zum Ende vorhanden")
    }
}

impl Drop for Conn<'_> {
    fn drop(&mut self) {
        let mut idle = self.db.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.len() < 8 {
            idle.extend(self.c.take());
        }
    }
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Self { path: path.to_owned(), idle: Mutex::default() };
        let c = db.conn()?;
        c.execute_batch(SCHEMA)?;
        for (table, column, def) in COLUMNS {
            let found = c.prepare("SELECT 1 FROM pragma_table_info(?) WHERE name=?")?.exists([table, column])?;
            if !found {
                c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {def}")).with_context(|| format!("{table}.{column}"))?;
            }
        }
        LATER.iter().try_for_each(|q| c.execute_batch(q))?;
        drop(c);
        Ok(db)
    }

    pub fn conn(&self) -> rusqlite::Result<Conn<'_>> {
        let idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let c = match idle {
            Some(c) => c,
            None => {
                let mut c = Connection::open(&self.path)?;
                // Eine ausgelastete Platte braucht zum Schreiben auch einmal länger
                c.busy_timeout(Duration::from_secs(60))?;
                // Wer erst liest und dann schreibt, bekäme sonst sofort einen Fehler, wenn ihm jemand zuvorkommt
                c.set_transaction_behavior(TransactionBehavior::Immediate);
                c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
                c.set_prepared_statement_cache_capacity(64);
                // LIKE kennt Groß- und Kleinschreibung nur ohne Umlaute. Der gesuchte Text ist schon klein geschrieben
                let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
                c.create_scalar_function("finds", 2, flags, |x| Ok(x.get::<String>(0)?.to_lowercase().contains(x.get_raw(1).as_str()?)))?;
                c
            }
        };
        Ok(Conn { db: self, c: Some(c) })
    }

    /// Führt einen Befehl aus und liefert die Zahl der geänderten Zeilen.
    pub fn exec(&self, sql: &str, p: impl Params) -> rusqlite::Result<usize> {
        self.conn()?.prepare_cached(sql)?.execute(p)
    }

    pub fn insert(&self, sql: &str, p: impl Params) -> rusqlite::Result<i64> {
        self.conn()?.prepare_cached(sql)?.insert(p)
    }

    /// Die erste Zeile, wenn es eine gibt.
    pub fn row<T>(&self, sql: &str, p: impl Params, f: impl FnOnce(&Row) -> rusqlite::Result<T>) -> rusqlite::Result<Option<T>> {
        self.conn()?.prepare_cached(sql)?.query_row(p, f).optional()
    }

    /// Die erste Spalte der ersten Zeile, wenn es eine gibt.
    pub fn get<T: FromSql>(&self, sql: &str, p: impl Params) -> rusqlite::Result<Option<T>> {
        self.row(sql, p, |r| r.get(0))
    }

    pub fn count(&self, sql: &str, p: impl Params) -> rusqlite::Result<i64> {
        Ok(self.get(sql, p)?.unwrap_or(0))
    }

    pub fn rows<T>(&self, sql: &str, p: impl Params, f: impl FnMut(&Row) -> rusqlite::Result<T>) -> rusqlite::Result<Vec<T>> {
        self.conn()?.prepare_cached(sql)?.query_map(p, f)?.collect()
    }

    /// Die erste Spalte aller Zeilen.
    pub fn column<T: FromSql>(&self, sql: &str, p: impl Params) -> rusqlite::Result<Vec<T>> {
        self.rows(sql, p, |r| r.get(0))
    }

    /// Eine Einstellung. Leer bedeutet wie im Formular "Standard".
    pub fn setting(&self, key: &str, default: &str) -> String {
        match self.get::<String>("SELECT value FROM settings WHERE key=?", [key]) {
            Ok(Some(v)) if !v.is_empty() => v,
            _ => default.to_owned(),
        }
    }

    pub fn setting_int(&self, key: &str, default: i64) -> i64 {
        self.setting(key, "").parse().unwrap_or(default)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.exec("INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [key, value])?;
        Ok(())
    }

    pub fn audit(&self, user: &str, action: &str, detail: &str) {
        log!("[audit] {user}: {action} {detail}");
        if let Err(e) = self.exec("INSERT INTO audit(time,user,action,detail) VALUES(?,?,?,?)", (now(), user, action, detail)) {
            log!("Protokoll: {e}");
        }
    }
}
