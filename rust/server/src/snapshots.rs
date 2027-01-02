//! Sicherungen anzeigen, prüfen und Dateien daraus zurückspielen.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::jobs::{RESTORE_FILES, local};
use crate::state::{Server, lock};
use crate::tasks::Task;
use anyhow::{Context, Result, anyhow, bail, ensure};
use bastion_core::layout::{self, image_disks};
use bastion_core::model::{ChunkReader, Id, Kind, Snapshot, nullable, read_tree};
use bastion_core::store::{self, Store};
use rusqlite::ToSql;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// Name des gesicherten Systems. Ist es aus Bastion entfernt, steht er noch im Backup.
pub const HOST: &str = "COALESCE(NULLIF(a.hostname,''),NULLIF(json_extract(s.data,'$.hostname'),''),'?')";

/// Namen der VMs in der Sicherung eines Hosts.
const VMS: &str = "(SELECT json_group_array(json_extract(v.value,'$.key')) FROM json_each(s.data,'$.volumes') v)";

pub fn query(s: &Server, filter: &str, args: &[&dyn ToSql], limit: i64) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT s.id,s.agent_id,{HOST},s.plan_id,COALESCE(p.name,''),s.time,s.kind,s.files,s.bytes,s.new_bytes,s.keep,
         s.verified,s.verify_ok,s.verify_msg,COALESCE(json_extract(s.data,'$.imported'),''),s.locked_until,s.note,s.storage_id,
         CASE s.kind WHEN 'vm' THEN {VMS} END
         FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id LEFT JOIN plans p ON p.id=s.plan_id {filter} ORDER BY s.time DESC LIMIT {limit}"
    );
    // 0 heißt: auf dem Standardziel
    let standard = s.default_storage().unwrap_or(0);
    let ahead = s.lock_clock.ahead();
    Ok(s.db.rows(&sql, args, |r| {
        let text = |i| r.get::<_, String>(i);
        let int = |i| r.get::<_, i64>(i);
        let storage = Some(int(17)?).filter(|id| *id != 0).unwrap_or(standard);
        Ok(json!({"id": text(0)?, "agent_id": text(1)?, "hostname": text(2)?, "plan_id": int(3)?, "plan_name": text(4)?, "time": int(5)?,
            "kind": text(6)?, "files": int(7)?, "bytes": int(8)?, "new_bytes": int(9)?, "keep": r.get::<_, bool>(10)?, "verified": int(11)?,
            "verify_ok": r.get::<_, bool>(12)?, "verify_msg": text(13)?, "imported": text(14)?, "note": text(16)?,
            "locked_until": Some(int(15)?).filter(|t| *t > 0).map_or(0, |t| t + ahead),
            "storage_id": storage, "vms": r.get::<_, Option<String>>(18)?.and_then(|t| serde_json::from_str::<Value>(&t).ok())}))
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
    if snap.kind == "vm"
        && let Ok(store) = s.store(s.snapshot_storage(id)?)
    {
        for v in &mut volumes {
            // Ohne diese Angabe fehlt nur der Hinweis zum Platz auf dem Ziel
            v.used = v.occupied(|id| store.get(id)).map_or(0, |d| d.values().sum());
        }
    }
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

/// Eine Zeile, die auch in eine Liste passt.
pub fn check_note(note: &str) -> Result<String> {
    let note = note.trim();
    ensure!(note.chars().count() <= 200, "Die Notiz darf höchstens 200 Zeichen lang sein");
    ensure!(!note.chars().any(char::is_control), "Die Notiz enthält ungültige Zeichen");
    Ok(note.into())
}

pub fn note(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct New {
        note: String,
    }
    let (id, note) = (r.param("id"), check_note(&r.json::<New>()?.note).code(400)?);
    if s.db.exec("UPDATE snapshots SET note=? WHERE id=? AND deleted=0", (&note, id))? == 0 {
        return fail(404, "Backup nicht gefunden");
    }
    s.db.audit(&u.name, "snapshot_note", &format!("{id} {note}"));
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
    let sql = format!("SELECT {HOST} FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id WHERE s.id=? AND s.deleted=0");
    let host: String = s.db.get(&sql, [snapshot])?.context("Backup nicht gefunden")?;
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
            s.checked(&snapshot, &r)?;
        }
        r
    }))
}

/// Was in den Dateilisten einer Sicherung steht.
pub struct Contents {
    pub ids: HashSet<Id>,
    boot: HashMap<String, i64>,
}

impl Contents {
    pub fn of(snap: &Snapshot, store: &Store) -> Result<Self> {
        let mut all = Self { ids: HashSet::new(), boot: HashMap::new() };
        for v in &snap.volumes {
            all.ids.extend(&v.tree);
            let tree = || ChunkReader::new(&v.tree, |id| store.get(id));
            let mut links: HashMap<String, Vec<String>> = HashMap::new();
            let mut read = read_tree(tree(), |n| {
                all.ids.extend(&n.chunks);
                let path = n.path.to_lowercase();
                if boot_file(&path) {
                    if n.kind == Kind::Hardlink {
                        links.entry(n.link).or_default().push(path);
                    } else {
                        all.boot.insert(path, n.size);
                    }
                }
                Ok(())
            });
            // Windows 11 25H2 und Server 2025 verknüpfen winload.efi. Die
            // Größe steht nur bei der Datei, auf die der Eintrag zeigt.
            if read.is_ok() && !links.is_empty() {
                read = read_tree(tree(), |n| {
                    if n.kind == Kind::File {
                        all.boot.extend(links.remove(&n.path).into_iter().flatten().map(|path| (path, n.size)));
                    }
                    Ok(())
                });
            }
            if read.is_err() {
                there(store)?;
            }
            read.with_context(|| format!("Verzeichnisbaum von {} nicht lesbar", v.key))?;
        }
        Ok(all)
    }

    /// Wie viele Blöcke nicht im Speicher sind.
    pub fn missing(&self, store: &Store) -> usize {
        self.ids.iter().filter(|id| !store.has(id)).count()
    }

    /// Würde ein ganzes System starten?
    fn bootable(&self, snap: &Snapshot) -> Result<()> {
        if snap.kind != "image" {
            return Ok(());
        }
        ensure!(snap.layout.is_some(), "Image ohne Datenträger-Layout – Wiederherstellung auf leere Festplatte nicht möglich");
        boot_check(&snap.os, &self.boot)
    }
}

impl Server {
    fn checked(&self, snapshot: &str, r: &Result<String>) -> Result<()> {
        let msg = r.as_ref().map_or_else(|e| format!("{e:#}"), Clone::clone);
        self.db.exec("UPDATE snapshots SET verified=?,verify_ok=?,verify_msg=? WHERE id=?", (now(), r.is_ok(), msg, snapshot))?;
        Ok(())
    }

    /// Hält fest, dass alle Daten da sind und ob das System starten könnte.
    /// Ob sie auch lesbar sind, prüft nach und nach `checks::nightly`.
    pub fn complete(&self, snap: &Snapshot, all: &Contents) -> Result<()> {
        let r = all.bootable(snap).map(|()| "Vollständig, alle Daten vorhanden".to_owned());
        self.checked(&snap.id, &r)?;
        let Err(e) = r else { return Ok(()) };
        if self.db.setting("notify_failure", "1") != "1" {
            return Ok(());
        }
        let body = format!("Das Backup {} von {} ist nicht vollständig:\n\n{e:#}\n\n{}\n", snap.id, snap.hostname, self.public_url());
        self.mail(&format!("[Bastion] Backup von {} nicht vollständig", snap.hostname), &body)
    }

    /// Holt das für eine Sicherung nach, die noch nie geprüft wurde.
    pub fn look_over(&self, snapshot: &str) -> Result<()> {
        let Some(snap) = self.snapshot(snapshot)? else { return Ok(()) };
        let store = self.store(self.snapshot_storage(snapshot)?).context(Away)?;
        let all = match Contents::of(&snap, &store) {
            Err(e) if e.is::<Away>() => return Err(e),
            Err(e) => return self.mark_damaged(snapshot, &format!("{e:#}")),
            Ok(all) => all,
        };
        let missing = all.missing(&store);
        if missing > 0 {
            there(&store)?;
            return self.mark_damaged(snapshot, &format!("{missing} Datenblöcke fehlen, Backup nur teilweise wiederherstellbar"));
        }
        self.complete(&snap, &all)
    }
}

fn check(s: &Server, t: &Task, snapshot: &str, host: &str) -> Result<String> {
    t.check()?;
    t.progress(0.0, 0, 0, &format!("Prüfe Backup von {host}"))?;
    let snap = s.snapshot(snapshot)?.context("Backup nicht gefunden")?;
    let store = s.store(s.snapshot_storage(snapshot)?).context(Away)?;
    t.log(&format!("Prüfe Backup {snapshot} von {host} ({}, {})", snap.kind, local(s.snapshot_time(snapshot)?, "%d.%m.%Y %H:%M")))?;

    // 1. Dateilisten lesbar?
    let all = Contents::of(&snap, &store)?;
    let ids = &all.ids;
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
    all.bootable(&snap)?;
    if snap.kind == "image" {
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

#[cfg(test)]
mod tests {
    use super::*;
    use bastion_core::model::Volume;

    #[test]
    fn boot_files() {
        let files = |l: &[&str]| l.iter().map(|p| ((*p).to_owned(), 1)).collect::<HashMap<_, _>>();
        assert!(boot_check("windows", &files(&[HIVE, KERNEL, LOADER[1]])).is_ok());
        assert!(boot_check("windows", &files(&[HIVE, LOADER[0]])).unwrap_err().to_string().contains("ntoskrnl"));
        assert!(boot_check("linux", &files(&["etc/fstab", "vmlinuz-6.1"])).is_ok());
        assert!(boot_check("linux", &files(&["etc/fstab"])).is_err());
    }

    #[test]
    fn host_of_removed_system() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            r#"CREATE TABLE agents(id TEXT, hostname TEXT); CREATE TABLE snapshots(id INTEGER, agent_id TEXT, data TEXT);
            INSERT INTO agents VALUES('a','neu'),('b','');
            INSERT INTO snapshots VALUES(1,'a','{"hostname":"alt"}'),(2,'weg','{"hostname":"pc7"}'),(3,'b','{"hostname":"pc8"}'),(4,'weg','{}');"#,
        )
        .unwrap();
        let sql = format!("SELECT {HOST} FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id ORDER BY s.id");
        let names: Vec<String> = c.prepare(&sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(names, ["neu", "pc7", "pc8", "?"]);
    }

    #[test]
    fn linked_boot_files() {
        let dir = std::env::temp_dir().join(format!("bastion-links-{}", std::process::id()));
        let store = Store::open(&dir, &[7; 32]).unwrap();
        let check = |target: &str| {
            let tree = [
                json!({"p": "Windows/System32/Boot/winload.efi", "t": "f", "s": 9}),
                json!({"p": "Windows/System32/config/SYSTEM", "t": "f", "s": 9}),
                json!({"p": "Windows/System32/ntoskrnl.exe", "t": "f", "s": 9}),
                json!({"p": "Windows/System32/winload.efi", "t": "h", "l": target}),
            ];
            let id = store.put(tree.map(|n| format!("{n}\n")).concat().as_bytes()).unwrap();
            let volumes = vec![Volume { key: "C:".into(), tree: vec![id], ..Volume::default() }];
            let snap = Snapshot { volumes, ..Snapshot::default() };
            boot_check("windows", &Contents::of(&snap, &store).unwrap().boot)
        };
        assert!(check("Windows/System32/Boot/winload.efi").is_ok());
        assert!(check("Windows/fehlt").unwrap_err().to_string().contains("winload"));
        std::fs::remove_dir_all(&dir).unwrap();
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
