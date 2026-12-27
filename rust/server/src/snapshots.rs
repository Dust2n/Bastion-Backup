//! Sicherungen anzeigen, prüfen und Dateien daraus zurückspielen.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::jobs::{RESTORE_FILES, local};
use crate::state::{Server, lock};
use crate::tasks::Task;
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::layout::{self, image_disks};
use bastion_core::model::{ChunkReader, Id, nullable, read_tree};
use bastion_core::store::{self, Store};
use rusqlite::ToSql;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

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
        a => json(&query(s, "WHERE s.agent_id=? AND s.deleted=0", &[&a], 20000)?),
    }
}

pub fn one(s: &App, r: &Req, _: &User) -> Reply {
    let id = r.param("id");
    let Some(mut snap) = s.snapshot(id)? else { return fail(404, "Backup nicht gefunden") };
    let (disks, error) = match image_disks(&snap) {
        _ if snap.kind != "image" => (None, String::new()),
        Ok(d) => (Some(d), String::new()),
        Err(e) => (None, format!("{e:#}")),
    };
    let system = layout::machine(&snap)?.and_then(|m| m.disks.into_iter().rfind(|d| d.system));
    let required = system.as_ref().map_or(0, |d| d.with_sizes(&layout::volume_sizes(&snap)).required());
    // Die Blocknummern der Dateilisten braucht die Oberfläche nicht
    let mut volumes = std::mem::take(&mut snap.volumes);
    volumes.iter_mut().for_each(|v| v.tree.clear());
    let row = |r: &rusqlite::Row| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?));
    let (at, good, msg) = s.db.row("SELECT verified,verify_ok,verify_msg FROM snapshots WHERE id=?", [id], row)?.unwrap_or_default();
    json(&json!({"snapshot": snap, "volumes": volumes, "system_disk": system, "required_disk": required, "image_disks": disks,
        "image_error": error, "verified": at, "verify_ok": good, "verify_msg": msg}))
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

/// Der Speicherort antwortet nicht. Über seine Backups sagt das nichts.
#[derive(Debug, Clone, Copy)]
pub struct Away;

impl std::fmt::Display for Away {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Speicherort nicht verfügbar")
    }
}

fn there(store: &Store) -> Result<()> {
    let found = store::look(store.dir()).with_context(|| store.dir().display().to_string()).context(Away)?;
    if found { Ok(()) } else { Err(anyhow!("unter {} liegen keine Bastion-Daten mehr", store.dir().display()).context(Away)) }
}

/// Prüft einen Block. Der äußere Fehler heißt `Away`, erst der innere sagt
/// etwas über den Block. Er wird zweimal gelesen, falls das NAS nur kurz weg war.
pub fn verify_block(store: &Store, id: &Id) -> Result<Result<()>> {
    if store.verify(id).is_ok() {
        return Ok(Ok(()));
    }
    there(store)?;
    let again = store.verify(id);
    if again.is_err() {
        there(store)?;
    }
    Ok(again)
}

pub fn verify(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.param("id");
    let job = start_verify(s, id, &u.name, "", "").code(404)?;
    s.db.audit(&u.name, "snapshot_verify", id);
    json(&json!({"job_id": job}))
}

/// Liest eine Sicherung ganz, wie eine Wiederherstellung es täte. Bei einem
/// geplanten Test stehen Rechner und Umfang dabei.
pub fn start_verify(s: &App, snapshot: &str, by: &str, source: &str, scope: &str) -> Result<i64> {
    let sql = "SELECT COALESCE(a.hostname,'?') FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id WHERE s.id=? AND s.deleted=0";
    let host: String = s.db.get(sql, [snapshot])?.context("Backup nicht gefunden")?;
    let params = json!({"snapshot": snapshot, "hostname": host, "source": source, "vm": scope});
    let task = Task::new(s, 0, "verify", &params, by, &format!("Prüfung von {host} wartet"), snapshot)?;
    let (s, snapshot) = (s.clone(), snapshot.to_owned());
    Ok(task.start(move |t| {
        // Immer nur eine: Sie liest sehr viele Daten
        let _one = lock(&s.verifying);
        let r = check(&s, t, &snapshot, &host);
        // Ein Abbruch oder ein stummes NAS sagt nichts über die Sicherung
        let away = r.as_ref().is_err_and(|e| e.is::<Away>());
        if !away && t.check().is_ok() {
            let msg = r.as_ref().map_or_else(|e| format!("{e:#}"), Clone::clone);
            s.db.exec("UPDATE snapshots SET verified=?,verify_ok=?,verify_msg=? WHERE id=?", (now(), r.is_ok(), msg, &snapshot))?;
        }
        r
    }))
}

fn check(s: &Server, t: &Task, snapshot: &str, host: &str) -> Result<String> {
    t.check()?;
    t.progress(0.0, 0, 0, &format!("Prüfe Backup von {host}"))?;
    let snap = s.snapshot(snapshot)?.context("Backup nicht gefunden")?;
    let store = s.store(s.snapshot_storage(snapshot)?).context(Away)?;
    t.log(&format!("Prüfe Backup {snapshot} von {host} ({}, {})", snap.kind, local(s.snapshot_time(snapshot)?, "%d.%m.%Y %H:%M")))?;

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
        if read.is_err() {
            there(&store)?;
        }
        read.with_context(|| format!("Verzeichnisbaum von {} nicht lesbar", v.key))?;
    }
    t.log(&format!("{} Datenblöcke zu prüfen", ids.len()))?;

    // 2. Jeder Block entschlüsselbar und unverändert?
    let start = Instant::now();
    let (mut bad, mut first) = (0, String::new());
    for (n, id) in store.in_order(ids.iter().copied()).iter().enumerate() {
        if let Err(e) = verify_block(&store, id)? {
            bad += 1;
            if bad == 1 {
                first = format!("{e:#}");
            }
        }
        t.pass(0)?;
        if t.due()? {
            let msg = format!("Prüfe Backup von {host}: {} von {} Blöcken", n + 1, ids.len());
            t.progress((n + 1) as f64 * 95.0 / ids.len() as f64, 0, n as i64 + 1, &msg)?;
        }
    }
    t.progress(95.0, 0, ids.len() as i64, "")?;
    if bad > 0 {
        bail!("{bad} von {} Datenblöcken fehlen oder sind beschädigt (z. B. {first}) – Wiederherstellung wäre unvollständig", ids.len());
    }

    // 3. Würde ein ganzes System starten?
    if snap.kind == "image" {
        ensure!(snap.layout.is_some(), "Image ohne Datenträger-Layout – Wiederherstellung auf leere Festplatte nicht möglich");
        boot_check(&snap.os, &boot)?;
        t.log("Startdateien vorhanden, Datenträger-Layout vollständig")?;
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
        start_verify(s, &id, "Zeitplan", "", "")?;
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

    #[test]
    fn missing_storage_is_no_damage() {
        let dir = std::env::temp_dir().join(format!("bastion-verify-{}", std::process::id()));
        let gone = dir.with_extension("weg");
        let id = Store::open(&dir, &[7; 32]).unwrap().put(b"Inhalt").unwrap();
        // Neu geöffnet, damit kein Pack mehr offen ist
        let store = Store::open(&dir, &[7; 32]).unwrap();
        std::fs::rename(&dir, &gone).unwrap();
        assert!(verify_block(&store, &id).unwrap_err().is::<Away>());
        std::fs::rename(&gone, &dir).unwrap();
        assert!(verify_block(&store, &id).unwrap().is_ok());
        assert!(verify_block(&store, &Id::of(b"nie gespeichert")).unwrap().is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
