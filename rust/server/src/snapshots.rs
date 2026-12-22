//! Sicherungen anzeigen, prüfen und Dateien daraus zurückspielen.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::jobs::{RESTORE_FILES, local};
use crate::state::{Server, lock};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::model::{ChunkReader, Id, nullable, read_tree};
use rusqlite::ToSql;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn query(s: &Server, filter: &str, args: &[&dyn ToSql], limit: i64) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT s.id,s.agent_id,COALESCE(a.hostname,'?'),s.plan_id,COALESCE(p.name,''),s.time,s.kind,s.files,s.bytes,s.new_bytes,s.keep,
         s.verified,s.verify_ok,s.verify_msg,COALESCE(json_extract(s.data,'$.imported'),''),s.locked_until
         FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id LEFT JOIN plans p ON p.id=s.plan_id {filter} ORDER BY s.time DESC LIMIT {limit}"
    );
    Ok(s.db.rows(&sql, args, |r| {
        let text = |i| r.get::<_, String>(i);
        let int = |i| r.get::<_, i64>(i);
        Ok(json!({"id": text(0)?, "agent_id": text(1)?, "hostname": text(2)?, "plan_id": int(3)?, "plan_name": text(4)?, "time": int(5)?,
            "kind": text(6)?, "files": int(7)?, "bytes": int(8)?, "new_bytes": int(9)?, "keep": r.get::<_, bool>(10)?, "verified": int(11)?,
            "verify_ok": r.get::<_, bool>(12)?, "verify_msg": text(13)?, "imported": text(14)?, "locked_until": int(15)?}))
    })?)
}

pub fn all(s: &App, r: &Req, _: &User) -> Reply {
    match r.query("agent") {
        "" => json(&query(s, "WHERE s.deleted=0", &[], 20000)?),
        a => json(&query(s, "WHERE s.agent_id=? AND s.deleted=0", &[&a], 500)?),
    }
}

pub fn one(s: &App, r: &Req, _: &User) -> Reply {
    let id = r.param("id");
    let Some(mut snap) = s.snapshot(id)? else { return fail(404, "Backup nicht gefunden") };
    // Die Blocknummern der Dateilisten braucht die Oberfläche nicht
    let mut volumes = std::mem::take(&mut snap.volumes);
    volumes.iter_mut().for_each(|v| v.tree.clear());
    let row = |r: &rusqlite::Row| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?));
    let (at, good, msg) = s.db.row("SELECT verified,verify_ok,verify_msg FROM snapshots WHERE id=?", [id], row)?.unwrap_or_default();
    json(&json!({"snapshot": snap, "volumes": volumes, "system_disk": null, "required_disk": 0, "image_disks": null,
        "image_error": "Ganze Systeme lassen sich in der Rust-Version noch nicht zurückspielen", "verified": at, "verify_ok": good, "verify_msg": msg}))
}

pub fn keep(s: &App, r: &Req, _: &User) -> Reply {
    #[derive(Deserialize)]
    struct Keep {
        keep: bool,
    }
    let k: Keep = r.json()?;
    s.db.exec("UPDATE snapshots SET keep=? WHERE id=?", (k.keep, r.param("id")))?;
    ok()
}

pub fn restore_files(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Restore {
        agent_id: String,
        volume: String,
        #[serde(deserialize_with = "nullable")]
        paths: Vec<String>,
        target: String,
        overwrite: String,
        format: bool,
    }
    let Some(snap) = s.snapshot(r.param("id"))? else { return fail(404, "Backup nicht gefunden") };
    let mut q: Restore = r.json()?;
    if q.agent_id.is_empty() {
        q.agent_id.clone_from(&snap.agent_id);
    }
    if q.agent_id != snap.agent_id && q.target.is_empty() {
        return fail(400, "Bei Wiederherstellung auf einen anderen Rechner muss ein Zielordner angegeben werden");
    }
    if q.paths.is_empty() && q.target.is_empty() && !q.format && snap.kind == "image" {
        let list = |v: &Value, k: &str| v[k].as_array().cloned().unwrap_or_default();
        let disks = snap.layout.as_ref().map(|l| list(l, "disks")).unwrap_or_default();
        if disks.iter().flat_map(|d| list(d, "partitions")).any(|p| p["volume"] == q.volume && p["role"] == "system") {
            return fail(400, "Das System-Volume bitte über die Image-Wiederherstellung zurücksetzen");
        }
    }
    let mut params = json!({"snapshot_id": snap.id, "volume": q.volume, "paths": q.paths});
    for (k, v) in [("target", &q.target), ("overwrite", &q.overwrite)] {
        if !v.is_empty() {
            params[k] = json!(v);
        }
    }
    if q.format {
        params["format"] = json!(true);
    }
    let job = s.enqueue(&q.agent_id, 0, RESTORE_FILES, &params, &u.name)?;
    let detail = format!("{} {} {} Pfade → {} {}", snap.id, q.volume, q.paths.len(), q.agent_id, q.target);
    s.db.audit(&u.name, "restore_files", &detail);
    json(&json!({"job_id": job}))
}

// ---------- Prüfen ----------

pub fn verify(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.param("id");
    let job = start_verify(s, id, &u.name).code(404)?;
    s.db.audit(&u.name, "snapshot_verify", id);
    json(&json!({"job_id": job}))
}

/// Liest eine Sicherung ganz, wie eine Wiederherstellung es täte.
fn start_verify(s: &App, snapshot: &str, by: &str) -> Result<i64> {
    let sql = "SELECT COALESCE(a.hostname,'?') FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id WHERE s.id=? AND s.deleted=0";
    let host: String = s.db.get(sql, [snapshot])?.context("Backup nicht gefunden")?;
    let params = json!({"snapshot": snapshot, "hostname": host, "source": "", "vm": ""}).to_string();
    let job = s.db.insert(
        "INSERT INTO jobs(agent_id,plan_id,type,params,status,created,started,created_by,message,snapshot_id) VALUES('',0,'verify',?,'running',?,?,?,?,?)",
        (params, now(), now(), by, format!("Prüfung von {host} wartet"), snapshot),
    )?;
    s.publish_job(job);
    let (s, snapshot) = (s.clone(), snapshot.to_owned());
    tokio::task::spawn_blocking(move || {
        // Immer nur eine: Sie liest sehr viele Daten
        let _one = lock(&s.verifying);
        let result = check(&s, job, &snapshot, &host);
        let good = result.is_ok();
        let msg = result.unwrap_or_else(|e| format!("{e:#}"));
        let end = || -> Result<()> {
            log(&s, job, &msg)?;
            let sql =
                "UPDATE jobs SET status=?1,message=?2,finished=?3,percent=CASE WHEN ?1='success' THEN 100 ELSE percent END WHERE id=?4";
            s.db.exec(sql, (if good { "success" } else { "failed" }, &msg, now(), job))?;
            s.db.exec("UPDATE snapshots SET verified=?,verify_ok=?,verify_msg=? WHERE id=?", (now(), good, &msg, &snapshot))?;
            Ok(())
        };
        if let Err(e) = end() {
            eprintln!("Prüfung {job}: {e:#}");
        }
        s.speeds.forget(job);
        s.publish_job(job);
    });
    Ok(job)
}

fn log(s: &Server, job: i64, line: &str) -> Result<()> {
    s.append_log(job, &[format!("{} {line}", local(now(), "%H:%M:%S"))])
}

fn check(s: &Server, job: i64, snapshot: &str, host: &str) -> Result<String> {
    s.db.exec("UPDATE jobs SET message=? WHERE id=?", (format!("Prüfe Backup von {host}"), job))?;
    s.publish_job(job);
    let snap = s.snapshot(snapshot)?.context("Backup nicht gefunden")?;
    let store = s.store(s.snapshot_storage(snapshot)?).context("Speicherort nicht verfügbar")?;
    log(s, job, &format!("Prüfe Backup {snapshot} von {host} ({}, {})", snap.kind, local(s.snapshot_time(snapshot)?, "%d.%m.%Y %H:%M")))?;

    // 1. Dateilisten lesbar?
    let mut ids: HashSet<Id> = HashSet::new();
    let mut boot = HashMap::new();
    for v in &snap.volumes {
        ids.extend(&v.tree);
        let read = read_tree(ChunkReader::new(&v.tree, |id| store.get(id)), |n| {
            ids.extend(&n.chunks);
            let path = n.path.to_lowercase();
            if boot_file(&path) {
                boot.insert(path, n.size);
            }
            Ok(())
        });
        read.with_context(|| format!("Verzeichnisbaum von {} nicht lesbar", v.key))?;
    }
    log(s, job, &format!("{} Datenblöcke zu prüfen", ids.len()))?;

    // 2. Jeder Block entschlüsselbar und unverändert?
    let (start, mut last) = (Instant::now(), Instant::now());
    let (mut bad, mut first) = (0, String::new());
    for (n, id) in ids.iter().enumerate() {
        if let Err(e) = store.verify(id) {
            bad += 1;
            if bad == 1 {
                first = format!("{e:#}");
            }
        }
        if last.elapsed() > Duration::from_secs(2) {
            last = Instant::now();
            ensure!(!s.stopping(), "Server wurde beendet");
            let msg = format!("Prüfe Backup von {host}: {} von {} Blöcken", n + 1, ids.len());
            let percent = (n + 1) as f64 * 95.0 / ids.len() as f64;
            s.db.exec("UPDATE jobs SET percent=?,files=?,message=? WHERE id=?", (percent, n as i64 + 1, msg, job))?;
            s.publish_job(job);
        }
    }
    s.db.exec("UPDATE jobs SET files=? WHERE id=?", (ids.len() as i64, job))?;
    if bad > 0 {
        bail!("{bad} von {} Datenblöcken fehlen oder sind beschädigt (z. B. {first}) – Wiederherstellung wäre unvollständig", ids.len());
    }

    // 3. Würde ein ganzes System starten?
    if snap.kind == "image" {
        ensure!(snap.layout.is_some(), "Image ohne Datenträger-Layout – Wiederherstellung auf leere Festplatte nicht möglich");
        boot_check(&snap.os, &boot)?;
        log(s, job, "Startdateien vorhanden, Datenträger-Layout vollständig")?;
    }
    Ok(format!("Backup vollständig wiederherstellbar: {} Datenblöcke geprüft in {}s", ids.len(), start.elapsed().as_secs()))
}

const HIVE: &str = "windows/system32/config/system";
const KERNEL: &str = "windows/system32/ntoskrnl.exe";
const LOADER: [&str; 2] = ["windows/system32/winload.efi", "windows/system32/winload.exe"];

fn linux_kernel(path: &str) -> bool {
    path.starts_with("boot/vmlinuz") || path.starts_with("vmlinuz")
}

fn boot_file(path: &str) -> bool {
    [HIVE, KERNEL, "etc/fstab"].contains(&path) || LOADER.contains(&path) || linux_kernel(path)
}

fn boot_check(os: &str, files: &HashMap<String, i64>) -> Result<()> {
    let has = |p: &str| files.get(p).is_some_and(|size| *size > 0);
    if os == "windows" {
        let mut missing: Vec<_> = [HIVE, KERNEL].into_iter().filter(|p| !has(p)).collect();
        if !LOADER.iter().any(|p| has(p)) {
            missing.push(LOADER[0]);
        }
        ensure!(missing.is_empty(), "Windows-Startdateien fehlen im Backup: {}", missing.join(", "));
        return Ok(());
    }
    ensure!(has("etc/fstab"), "Linux-Systemdateien fehlen im Backup (etc/fstab)");
    ensure!(files.iter().any(|(p, size)| linux_kernel(p) && *size > 0), "Linux-Kernel fehlt im Backup (/boot/vmlinuz*)");
    Ok(())
}

/// Prüft von jedem Rechner die neueste Sicherung, wenn es lange her ist.
pub fn scheduled_verify(s: &Arc<Server>) -> Result<()> {
    let days = s.db.setting_int("verify_days", 7);
    if days <= 0 {
        return Ok(());
    }
    let sql = "SELECT s.id FROM snapshots s WHERE s.deleted=0 AND s.time=(SELECT MAX(time) FROM snapshots WHERE agent_id=s.agent_id AND deleted=0)
        AND NOT EXISTS (SELECT 1 FROM snapshots v WHERE v.agent_id=s.agent_id AND v.deleted=0 AND v.verified>?)";
    for id in s.db.column::<String>(sql, [now() - days * 86400])? {
        start_verify(s, &id, "Zeitplan")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_files() {
        let files = |l: &[&str]| l.iter().map(|p| ((*p).to_owned(), 1)).collect::<HashMap<_, _>>();
        assert!(boot_check("windows", &files(&[HIVE, KERNEL, LOADER[1]])).is_ok());
        assert!(boot_check("windows", &files(&[HIVE, LOADER[0]])).unwrap_err().to_string().contains("ntoskrnl"));
        assert!(boot_check("linux", &files(&["etc/fstab", "vmlinuz-6.1"])).is_ok());
        assert!(boot_check("linux", &files(&["etc/fstab"])).is_err());
    }
}
