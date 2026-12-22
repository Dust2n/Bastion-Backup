//! Systemabbilder aus Acronis übernehmen: einzelne Dateien oder Archive aus
//! einer Quelle, die ein Windows-Agent durchsucht.
//!
//! Zugangsdaten liegen verschlüsselt bei der Quelle. Der Agent bekommt sie mit
//! dem Auftrag, gespeichert wird der ohne sie.

use crate::auth::{User, agent_id, sha, token};
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json};
use crate::jobs::{ACRONIS_SCAN, IMPORT, ONLINE, local};
use crate::state::Server;
use crate::vmrestore::{self, Options, Order};
use anyhow::{Context, Result, ensure};
use bastion_core::model::{Snapshot, nullable, zero};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Nach dem Import daraus gleich eine VM machen.
#[derive(Serialize, Deserialize, Clone)]
struct ThenVm {
    #[serde(default)]
    agent_id: String,
    #[serde(flatten)]
    options: Options,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Params {
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    files: Vec<String>,
    target_agent: String,
    /// Zeitpunkt der Sicherung, 0: Der Agent liest ihn aus dem Archiv.
    time: i64,
    source: String,
    #[serde(skip_serializing_if = "zero")]
    archive: String,
    #[serde(skip_serializing_if = "zero")]
    share_user: String,
    #[serde(skip_serializing_if = "zero")]
    share_password: String,
    #[serde(skip_serializing_if = "zero")]
    archive_password: String,
    /// Leer: das neueste.
    #[serde(skip_serializing_if = "zero")]
    backup_id: String,
    #[serde(skip_serializing_if = "zero")]
    source_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    then_vm: Option<ThenVm>,
}

fn path(p: &str) -> &str {
    p.trim().trim_matches('"')
}

fn has_ending(p: &str, endings: &[&str]) -> bool {
    p.rsplit_once('.').is_some_and(|(_, e)| endings.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Der Agent muss ein vorhandener Windows-Rechner sein.
fn check_reader(s: &Server, agent: &str, missing: &str, wrong: &str) -> Result<()> {
    let sql = "SELECT COALESCE(os,'') FROM agents WHERE id=? AND removed=0 AND imported=0";
    let os: String = s.db.get(sql, [agent])?.with_context(|| missing.to_owned())?;
    ensure!(os == "windows", "{wrong}");
    Ok(())
}

pub fn import(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct New {
        /// Der Rechner, der die Dateien liest.
        agent_id: String,
        /// Vorhandene Maschine, leer = neuer Eintrag.
        target: String,
        hostname: String,
        /// Ein neuer Eintrag, auch wenn das Archiv schon zu einer Maschine gehört.
        new_entry: bool,
        #[serde(flatten)]
        params: Params,
    }
    let mut q: New = r.fields()?;
    let p = &mut q.params;
    p.files = p.files.iter().map(|f| path(f).to_owned()).filter(|f| !f.is_empty()).collect();
    if let Some(f) = p.files.iter().find(|f| !has_ending(f, &["vhdx", "vhd"])) {
        return fail(400, format!("{f}: nur VHDX- oder VHD-Dateien (Acronis: Backup vorher in eine VM bzw. VHDX konvertieren)"));
    }
    p.archive = path(&p.archive).to_owned();
    if p.source_id != 0 {
        let agent = source_of(s, p.source_id, &p.archive).code(400)?;
        if q.agent_id.is_empty() {
            q.agent_id = agent;
        }
        let sql = "SELECT id FROM jobs WHERE type='import_image' AND lower(json_extract(params,'$.archive'))=lower(?)
            AND COALESCE(json_extract(params,'$.backup_id'),'')=? AND status IN ('queued','running','success')
            AND (status<>'success' OR snapshot_id IN (SELECT id FROM snapshots WHERE deleted=0)) LIMIT 1";
        if !p.backup_id.is_empty() {
            if let Some(job) = s.db.get::<i64>(sql, [&p.archive, &p.backup_id])? {
                return fail(409, format!("dieses Backup wurde schon importiert oder wird gerade importiert (Auftrag {job})"));
            }
        }
    }
    match (p.archive.is_empty(), p.files.is_empty()) {
        (true, true) => return fail(400, "keine Image-Datei angegeben"),
        (false, false) => return fail(400, "entweder ein Acronis-Archiv oder VHDX-Dateien angeben"),
        (false, _) if p.source_id == 0 && !has_ending(&p.archive, &["tibx", "tib"]) => {
            return fail(400, format!("{}: Pfad zu einer Acronis-Archivdatei (.tibx oder .tib) angeben", p.archive));
        }
        _ => {}
    }
    let wrong = "Der Import braucht einen Windows-Agent (er bindet die VHDX-Dateien ein)";
    check_reader(s, &q.agent_id, "Agent für den Import nicht gefunden", wrong).code(400)?;
    if p.time > now() + 86400 || (p.time <= 0 && p.archive.is_empty()) {
        p.time = now();
    }
    p.time = p.time.max(0);
    if p.source.is_empty() {
        p.source = "Acronis".into();
    }
    if let Some(vm) = &mut p.then_vm {
        // Ein Fehler soll sich vor dem langen Import zeigen
        let mut o = Order { agent_id: vm.agent_id.clone(), options: vm.options.clone(), ..Order::default() };
        vmrestore::check_target(s, &mut o, true).context("Neue VM").code(400)?;
        vm.options = o.options;
    }
    // Weitere Sicherungen aus demselben Archiv gehören zur selben Maschine
    if q.target.is_empty() && !p.archive.is_empty() && q.hostname.is_empty() && !q.new_entry {
        let sql = "SELECT g.id FROM jobs j JOIN agents g ON g.id=json_extract(j.params,'$.target_agent') AND g.removed=0
            WHERE j.type='import_image' AND lower(json_extract(j.params,'$.archive'))=lower(?) AND j.status IN ('queued','running','success')
            ORDER BY j.id DESC LIMIT 1";
        q.target = s.db.get(sql, [&p.archive])?.unwrap_or_default();
    }
    if q.target.is_empty() {
        q.target = agent_id()?;
        // Das Geheimnis kennt niemand: Unter dem Eintrag meldet sich keiner an
        let sql = "INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,imported) VALUES(?,?,'windows','amd64',?,?,1)";
        s.db.exec(sql, (&q.target, q.hostname.trim(), sha(&token()?), now()))?;
        s.publish("enrolled", &Value::Null);
    } else if s.db.count("SELECT COUNT(*) FROM agents WHERE id=? AND removed=0", [&q.target])? == 0 {
        return fail(400, "Zielmaschine nicht gefunden");
    }
    p.target_agent.clone_from(&q.target);
    p.share_user = p.share_user.trim().to_owned();
    let job = s.enqueue(&q.agent_id, 0, IMPORT, &json!(p), &u.name)?;
    let what = if p.archive.is_empty() { p.files.join(", ") } else { p.archive.clone() };
    let when = if p.time > 0 { local(p.time, "vom %d.%m.%Y %H:%M") } else { "aus dem Archiv".into() };
    let then = p.then_vm.as_ref().map(|v| format!(", danach als neue VM {}", v.options.name)).unwrap_or_default();
    let detail = format!("Auftrag {job}: {}-Backup {when} importieren ({what}) nach {}{then}", p.source, q.target);
    s.db.audit(&u.name, "import", &detail);
    json(&json!({"job_id": job, "target": q.target}))
}

/// Besitzer, Zeit und Herkunft kommen aus dem Auftrag, nicht vom Agent.
pub fn complete(s: &Server, snap: &mut Snapshot, params: &str) -> Result<()> {
    let p: Params = serde_json::from_str(params)?;
    (snap.plan_id, snap.kind, snap.parent) = (0, "image".into(), String::new());
    (snap.agent_id, snap.imported) = (p.target_agent, p.source);
    let named = snap.time.parse::<Timestamp>().map(Timestamp::as_second).ok().filter(|t| (946_684_800..=now() + 86400).contains(t));
    let time = if p.time > 0 { p.time } else { named.unwrap_or_else(now) };
    snap.time = Timestamp::from_second(time)?.to_string();

    let sql = "SELECT COALESCE(hostname,''),imported FROM agents WHERE id=?";
    let (host, imported) = s.db.row(sql, [&snap.agent_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?.unwrap_or_default();
    if !host.is_empty() {
        snap.hostname = host;
    } else if imported && !snap.hostname.is_empty() {
        // Acronis verschiebt Archive zwischen Ordnern: Ein früherer Import mit
        // diesem Namen bekommt auch diese Sicherung
        let sql = "SELECT a.id FROM agents a WHERE a.imported=1 AND a.removed=0 AND a.id<>?1 AND lower(a.hostname)=lower(?2)
            AND EXISTS(SELECT 1 FROM snapshots WHERE agent_id=a.id AND deleted=0)
            AND NOT EXISTS(SELECT 1 FROM snapshots WHERE agent_id=?1) ORDER BY a.enrolled LIMIT 1";
        if let Some(earlier) = s.db.get::<String>(sql, [&snap.agent_id, &snap.hostname])? {
            let sql = "UPDATE jobs SET params=json_set(params,'$.target_agent',?) WHERE type='import_image'
                AND json_extract(params,'$.target_agent')=?";
            s.db.exec(sql, [&earlier, &snap.agent_id])?;
            s.db.exec("DELETE FROM agents WHERE id=? AND imported=1", [&snap.agent_id])?;
            s.publish("enrolled", &Value::Null);
            snap.agent_id = earlier;
        } else {
            s.db.exec("UPDATE agents SET hostname=? WHERE id=? AND hostname=''", [&snap.hostname, &snap.agent_id])?;
        }
    }
    if imported && !snap.os_version.is_empty() {
        let layout = snap.layout.as_ref().map_or("null".into(), Value::to_string);
        s.db.exec("UPDATE agents SET os_version=?,layout=? WHERE id=?", [&snap.os_version, &layout, &snap.agent_id])?;
    }
    Ok(())
}

/// Entfernt eingegebene Passwörter aus beendeten Aufträgen.
pub fn scrub_secrets(s: &Server) -> Result<()> {
    s.db.exec(
        "UPDATE jobs SET params=json_remove(params,'$.share_password','$.archive_password')
         WHERE type IN ('import_image','acronis_scan') AND status NOT IN ('queued','running')
         AND (json_extract(params,'$.share_password') IS NOT NULL OR json_extract(params,'$.archive_password') IS NOT NULL)",
        [],
    )?;
    Ok(())
}

/// Macht aus dem fertigen Import eine VM, wenn das gewünscht war.
pub fn then_vm(s: &Server, job: i64, snapshot: &str) -> Result<()> {
    let sql = "SELECT params,COALESCE(created_by,'') FROM jobs WHERE id=?";
    let Some((params, by)) = s.db.row(sql, [job], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? else { return Ok(()) };
    let Some(vm) = serde_json::from_str::<Params>(&params)?.then_vm else { return Ok(()) };
    let name = vm.options.name.clone();
    let start = || {
        let snap = s.snapshot(snapshot)?.context("Backup nicht gefunden")?;
        let order = Order { agent_id: vm.agent_id, options: vm.options, ..Order::default() };
        vmrestore::start(s, &snap, order, if by.is_empty() { "Import" } else { &by })
    };
    let line = match start() {
        Ok(id) => {
            s.db.exec("UPDATE jobs SET params=json_set(params,'$.vm_job',?) WHERE id=?", [id, job])?;
            format!("Neue VM {name} wird angelegt: Auftrag {id}")
        }
        Err(e) => format!(
            "Neue VM konnte nicht angelegt werden: {e:#} – das importierte Backup ist gespeichert und kann von Hand wiederhergestellt werden."
        ),
    };
    s.append_log(job, &[line])?;
    s.publish_job(job);
    Ok(())
}

// ---------- Quellen ----------

pub fn sources(s: &App, _: &Req, _: &User) -> Reply {
    let sql =
        "SELECT a.id,a.name,a.path,a.agent_id,COALESCE(g.hostname,''),COALESCE(g.last_seen,0)>?,a.username,length(COALESCE(a.secret,''))>0,
        length(COALESCE(a.archive_secret,''))>0,a.catalog,a.scanned,a.scan_job,COALESCE(j.status,''),COALESCE(j.message,'')
        FROM acronis_sources a LEFT JOIN agents g ON g.id=a.agent_id LEFT JOIN jobs j ON j.id=a.scan_job ORDER BY a.name COLLATE NOCASE";
    let sources = s.db.rows(sql, [now() - ONLINE], |r| {
        let (text, int, flag) = (|i| r.get::<_, String>(i), |i| r.get::<_, i64>(i), |i| r.get::<_, bool>(i));
        Ok(json!({"id": int(0)?, "name": text(1)?, "path": text(2)?, "agent_id": text(3)?, "agent_host": text(4)?, "agent_online": flag(5)?,
            "username": text(6)?, "has_password": flag(7)?, "has_archive_password": flag(8)?,
            "catalog": serde_json::from_str::<Value>(&text(9)?).ok(), "scanned": int(10)?, "scan_job": int(11)?,
            "scan_status": text(12)?, "scan_message": text(13)?}))
    })?;
    let sql =
        "SELECT j.id,j.status,COALESCE(j.message,''),json_extract(j.params,'$.archive'),COALESCE(json_extract(j.params,'$.backup_id'),''),
        COALESCE(j.snapshot_id,''),COALESCE(json_extract(j.params,'$.target_agent'),''),COALESCE(g.hostname,''),COALESCE(j.finished,0),
        COALESCE(json_extract(j.params,'$.then_vm.name'),''),COALESCE(json_extract(j.params,'$.vm_job'),0)
        FROM jobs j LEFT JOIN agents g ON g.id=json_extract(j.params,'$.target_agent')
        WHERE j.type='import_image' AND COALESCE(json_extract(j.params,'$.archive'),'')<>'' ORDER BY j.id";
    let imports = s.db.rows(sql, [], |r| {
        let (text, int) = (|i| r.get::<_, String>(i), |i| r.get::<_, i64>(i));
        Ok(json!({"job_id": int(0)?, "status": text(1)?, "message": text(2)?, "archive": text(3)?, "backup_id": text(4)?,
            "snapshot_id": text(5)?, "target": text(6)?, "target_host": text(7)?, "finished": int(8)?, "vm_name": text(9)?, "vm_job": int(10)?}))
    })?;
    json(&json!({"sources": sources, "imports": imports}))
}

/// Leere Passwörter bedeuten beim Ändern: das alte behalten.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Source {
    name: String,
    path: String,
    agent_id: String,
    username: String,
    password: String,
    archive_password: String,
}

impl Source {
    fn read(s: &Server, r: &Req) -> Result<Self, crate::http::Fail> {
        let mut q: Self = r.fields()?;
        q.path = path(&q.path).trim_end_matches(['\\', '/']).to_owned();
        q.username = q.username.trim().to_owned();
        q.name = q.name.trim().to_owned();
        if q.name.is_empty() {
            q.name.clone_from(&q.path);
        }
        q.check(s).code(400)?;
        Ok(q)
    }

    fn check(&self, s: &Server) -> Result<()> {
        let absolute = self.path.starts_with(r"\\") || self.path.as_bytes().get(1) == Some(&b':');
        ensure!(absolute, r"Ordner als Freigabe (\\server\freigabe\ordner) oder lokalen Pfad (D:\Acronis) angeben");
        let comma = [&self.username, &self.password, &self.archive_password].iter().any(|v| v.contains(','));
        ensure!(!comma, "Benutzername und Passwörter dürfen kein Komma enthalten (Einschränkung von acrocmd)");
        check_reader(s, &self.agent_id, "lesenden Agent auswählen", "der lesende Agent muss ein Windows-Rechner mit Acronis-Agent sein")
    }
}

fn seal(s: &Server, v: &str) -> Result<Option<Vec<u8>>> {
    if v.is_empty() { Ok(None) } else { s.seal(v).map(Some) }
}

pub fn source_create(s: &App, r: &Req, u: &User) -> Reply {
    let q = Source::read(s, r)?;
    let sql = "INSERT INTO acronis_sources(name,path,agent_id,username,secret,archive_secret,created) VALUES(?,?,?,?,?,?,?)";
    let secrets = (seal(s, &q.password)?, seal(s, &q.archive_password)?);
    let id = s.db.insert(sql, (&q.name, &q.path, &q.agent_id, &q.username, secrets.0, secrets.1, now()))?;
    s.db.audit(&u.name, "acronis", &format!("Acronis-Quelle \"{}\" ({}) angelegt", q.name, q.path));
    json(&json!({"id": id, "job_id": scan(s, id, &u.name)?}))
}

pub fn source_update(s: &App, r: &Req, u: &User) -> Reply {
    let q = Source::read(s, r)?;
    let sql = "UPDATE acronis_sources SET name=?1,path=?2,agent_id=?3,username=?4,
        secret=CASE WHEN ?4='' THEN NULL ELSE COALESCE(?5,secret) END,archive_secret=COALESCE(?6,archive_secret) WHERE id=?7";
    let secrets = (seal(s, &q.password)?, seal(s, &q.archive_password)?);
    if s.db.exec(sql, (&q.name, &q.path, &q.agent_id, &q.username, secrets.0, secrets.1, r.id()))? == 0 {
        return fail(404, "Quelle nicht gefunden");
    }
    s.db.audit(&u.name, "acronis", &format!("Acronis-Quelle \"{}\" ({}) geändert", q.name, q.path));
    json(&json!({"ok": true}))
}

pub fn source_delete(s: &App, r: &Req, u: &User) -> Reply {
    let Some(name) = s.db.get::<String>("DELETE FROM acronis_sources WHERE id=? RETURNING name", [r.id()])? else {
        return fail(404, "Quelle nicht gefunden");
    };
    s.db.audit(&u.name, "acronis", &format!("Acronis-Quelle \"{name}\" entfernt (importierte Backups bleiben)"));
    json(&json!({"ok": true}))
}

pub fn source_scan(s: &App, r: &Req, u: &User) -> Reply {
    json(&json!({"job_id": scan(s, r.id(), &u.name).code(409)?}))
}

fn scan(s: &Server, id: i64, by: &str) -> Result<i64> {
    let sql = "SELECT path,agent_id,(SELECT id FROM jobs WHERE id=a.scan_job AND status IN ('queued','running')) FROM acronis_sources a WHERE id=?";
    let row = s.db.row(sql, [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<i64>>(2)?)))?;
    let (path, agent, running) = row.context("Quelle nicht gefunden")?;
    if let Some(job) = running {
        anyhow::bail!("die Quelle wird gerade durchsucht (Auftrag {job})");
    }
    let job = s.enqueue(&agent, 0, ACRONIS_SCAN, &json!({"source_id": id, "path": path}), by)?;
    s.db.exec("UPDATE acronis_sources SET scan_job=? WHERE id=?", [job, id])?;
    Ok(job)
}

/// Lesender Agent der Quelle, wenn das Archiv darin liegt.
fn source_of(s: &Server, id: i64, archive: &str) -> Result<String> {
    let sql = "SELECT path,agent_id FROM acronis_sources WHERE id=?";
    let row = s.db.row(sql, [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let (path, agent) = row.context("Acronis-Quelle nicht gefunden")?;
    let inside = archive.to_lowercase().starts_with(&(path.to_lowercase() + "\\"));
    ensure!(inside, "{archive} liegt nicht in der Quelle {path}");
    Ok(agent)
}

/// Ergänzt die Zugangsdaten der Quelle für den Agent.
pub fn with_secrets(s: &Server, p: &mut Value) -> Result<()> {
    let sql = "SELECT username,secret,archive_secret FROM acronis_sources WHERE id=?";
    let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, Option<Vec<u8>>>(1)?, r.get::<_, Option<Vec<u8>>>(2)?));
    let Some((user, secret, archive)) = s.db.row(sql, [p["source_id"].as_i64().unwrap_or(0)], row)? else { return Ok(()) };
    if !user.is_empty() {
        p["share_user"] = json!(user);
        if let Some(b) = secret {
            p["share_password"] = json!(s.unseal(&b)?);
        }
    }
    if let (Some(b), "") = (archive, p["archive_password"].as_str().unwrap_or("")) {
        p["archive_password"] = json!(s.unseal(&b)?);
    }
    Ok(())
}

pub fn store_catalog(s: &Server, job: i64, catalog: &Value) -> Result<()> {
    let sql = "UPDATE acronis_sources SET catalog=?,scanned=? WHERE id=(SELECT json_extract(params,'$.source_id') FROM jobs WHERE id=?)";
    s.db.exec(sql, (catalog.to_string(), now(), job))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endings() {
        assert!(has_ending(r"D:\a\Disk.VHDX", &["vhdx", "vhd"]) && !has_ending(r"D:\vhd", &["vhd"]));
        assert_eq!(path(" \"D:\\x y.tibx\" "), r"D:\x y.tibx");
    }
}
