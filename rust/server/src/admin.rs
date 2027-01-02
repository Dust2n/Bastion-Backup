//! Verwaltung: Übersicht, Speicherorte, Installationscodes, Einstellungen
//! und Konten.

use crate::auth::{Right, User, allowed, code, hash_password, role_name, sha};
use crate::checks::scrub;
use crate::cron::Cron;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::jobs::ONLINE;
use crate::machines::LAPTOPS;
use crate::schedule::clock;
use crate::share::{Login, Share};
use crate::state::{Server, disk_free, hostname, lock};
use crate::tasks::background;
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bastion_core::store::Store;
use jiff::{ToSpan, ZonedDateTime};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::Ordering::SeqCst;

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_default()
}

// ---------- Übersicht ----------

pub fn dashboard(s: &App, _: &Req, _: &User) -> Reply {
    let t = now();
    let pair = |r: &rusqlite::Row| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?));
    let two = |sql: &str, p: i64| -> Result<(i64, i64)> { Ok(s.db.row(sql, [p], pair)?.unwrap_or_default()) };
    let (agents, online) = two("SELECT COUNT(*),COALESCE(SUM(last_seen>?),0) FROM agents WHERE removed=0 AND imported=0", t - ONLINE)?;
    let sql = "SELECT COALESCE(SUM(status='success'),0),COALESCE(SUM(status='failed'),0) FROM jobs WHERE type='backup' AND finished>?";
    let (good, failed) = two(sql, t - 86400)?;
    // Daran erkennt die Oberfläche, ob seit dem letzten Blick eines dazukam
    let latest: Option<i64> = s.db.get("SELECT MAX(finished) FROM jobs WHERE type='backup' AND status='failed'", [])?.flatten();
    let sql = "SELECT COALESCE(SUM(status IN ('running','waiting')),0),COALESCE(SUM(status='queued'),0) FROM jobs WHERE id>? AND status IN ('queued','running','waiting')";
    let (running, queued) = two(sql, 0)?;
    let (snapshots, logical) = two("SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM snapshots WHERE deleted=? ", 0)?;
    let guests =
        s.db.count("SELECT COUNT(*) FROM vms WHERE gone=0 AND agent_id IN (SELECT id FROM agents WHERE removed=0 AND imported=0)", [])?;
    let finished: Option<i64> = s.db.get("SELECT MAX(finished) FROM jobs WHERE type='backup' AND status='success'", [])?.flatten();
    // Ein Laptop ohne Verbindung hat seine eigene Meldung
    let limits = s.limits();
    let sql = format!(
        "SELECT a.id,a.hostname,a.last_seen,COALESCE(MAX(sn.time),0) FROM agents a LEFT JOIN snapshots sn ON sn.agent_id=a.id AND sn.deleted=0
        WHERE a.removed=0 AND a.imported=0 AND NOT (a.last_seen<?3 AND a.id IN {LAPTOPS})
        GROUP BY a.id HAVING COALESCE(MAX(sn.time),0)<CASE WHEN a.id IN {LAPTOPS} THEN ?2 ELSE ?1 END ORDER BY a.hostname"
    );
    let problems = s.db.rows(&sql, [limits.backup, limits.laptop_backup, limits.laptop_seen], |r| {
        Ok(json!({"id": r.get::<_, String>(0)?, "hostname": r.get::<_, String>(1)?, "last_seen": r.get::<_, i64>(2)?, "last_backup": r.get::<_, i64>(3)?}))
    })?;
    json(&json!({"systems_total": agents + guests, "last_backup_finished": finished, "server_name": hostname(),
        "agents": agents, "online": online, "ok24": good, "failed24": failed, "last_failed": latest, "running": running, "queued": queued,
        "snapshots": snapshots, "logical_bytes": logical, "repo": parsed(&s.db.setting("repo_stats", "{}")),
        "scrub": parsed(&s.db.setting("scrub_result", "null")), "problems": problems, "stale_days": limits.stale_days, "laptop_days": limits.laptop_days, "warnings": warnings(s)?,
        "recent": crate::jobs::query(s, "", &[], 12)?}))
}

fn device(p: &Path) -> Option<u64> {
    fs::metadata(p).ok().map(|m| m.dev())
}

/// Fehler in der Einrichtung, die erst später wehtun.
fn warnings(s: &Server) -> Result<Vec<String>> {
    let mut out = vec![];
    if s.db.setting("public_url", "").is_empty() {
        out.push(format!("Die „Adresse für Agenten“ ist nicht eingetragen. Die Rechner verbinden sich deshalb mit dem Rechnernamen \"{}\", den sie oft nicht auflösen können. Unter Verwaltung → Allgemein mit IP-Adresse oder DNS-Namen eintragen.", hostname()));
    }
    let own = device(&s.dir);
    if s.storages()?.iter().all(|x| x.kind == "local" && own.is_some() && s.volume(x.id).is_ok_and(|v| v.device == own)) {
        out.push("Alle Speicherziele liegen auf derselben Platte wie der Server. Fällt sie aus, sind Server und Backups zugleich verloren. Ein Speicherziel auf einer zweiten Platte oder einem NAS anlegen.".into());
    }
    out.extend(lock(&s.disk_problems).iter().cloned());
    if ZonedDateTime::now().offset().seconds() == 0 && ZonedDateTime::now().strftime("%Z").to_string() == "UTC" {
        out.push("Die Uhr des Servers steht auf UTC. Zeitpläne laufen in Serverzeit, ein Backup um 22:00 startet in Deutschland also erst um 23:00 bzw. 24:00 Uhr. Unter Verwaltung → Allgemein die Zeitzone einstellen.".into());
    }
    if s.db.setting("dr_passphrase", "").is_empty() {
        out.push("Das Server-Backup ist nicht eingerichtet. Ohne es lassen sich die Backups nach dem Verlust des Servers nicht wiederherstellen (Schlüssel, Datenbank). Unter Verwaltung → Updates und Wartung eine Passphrase festlegen.".into());
    }
    Ok(out)
}

pub fn stats(s: &App, r: &Req, _: &User) -> Reply {
    let n: i64 = if r.query("days") == "30" { 30 } else { 14 };
    let t = ZonedDateTime::now();
    let first = t.date().checked_sub((n - 1).days())?;
    let from = first.to_zoned_datetime(t.time_zone().clone())?.timestamp().as_second();
    let day = |sec: i64| jiff::Timestamp::from_second(sec).unwrap_or_default().to_zoned_datetime(t.time_zone().clone()).date();
    let mut days = HashMap::<_, (i64, i64, i64)>::new();
    let sql = "SELECT finished,status='success' FROM jobs WHERE type='backup' AND finished>=? AND status IN ('success','failed')";
    for (at, good) in s.db.rows(sql, [from], |r| Ok((r.get(0)?, r.get::<_, bool>(1)?)))? {
        let d = days.entry(day(at)).or_default();
        if good { d.0 += 1 } else { d.1 += 1 }
    }
    for (at, bytes) in s.db.rows("SELECT time,new_bytes FROM snapshots WHERE time>=?", [from], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?)))? {
        days.entry(day(at)).or_default().2 += bytes;
    }
    let days = (0..n).map(|i| {
        let d = first.checked_add(i.days())?;
        let (good, failed, bytes) = days.get(&d).copied().unwrap_or_default();
        Ok(json!({"day": d.to_string(), "ok": good, "failed": failed, "new_bytes": bytes}))
    });
    let mut out = json!({"days": days.collect::<Result<Vec<_>>>()?});
    if n == 30 {
        out["health"] = json!(crate::machines::all_health(s)?);
        out["history"] = history(s)?;
        out["calendar"] = calendar(s, &t)?;
        out["at"] = json!(t.timestamp().as_second());
        out["zone"] = json!(t.strftime("%Z").to_string());
    }
    json(&out)
}

/// Merkt sich je Tag die letzte Belegung der Speicherorte.
pub fn record_volumes(s: &Server) -> Result<()> {
    let t = ZonedDateTime::now();
    let sql = "DELETE FROM volume_history WHERE day<? OR storage_id NOT IN (SELECT id FROM storages)";
    s.db.exec(sql, [t.date().checked_sub(29.days())?.to_string()])?;
    for st in s.storages()? {
        let Some((free, total)) = s.store(st.id).ok().and_then(|_| disk_free(&st.path)) else { continue };
        let sql = "INSERT INTO volume_history(storage_id,day,at,free,total) VALUES(?,?,?,?,?)
            ON CONFLICT(storage_id,day) DO UPDATE SET at=excluded.at,free=excluded.free,total=excluded.total";
        s.db.exec(sql, (st.id, t.date().to_string(), t.timestamp().as_second(), free, total))?;
    }
    Ok(())
}

fn history(s: &Server) -> Result<Value> {
    let mut out: HashMap<i64, Vec<Value>> = HashMap::new();
    for (id, v) in s.db.rows("SELECT storage_id,at,free,total FROM volume_history ORDER BY at", [], |r| {
        Ok((r.get(0)?, json!({"at": r.get::<_, i64>(1)?, "free": r.get::<_, i64>(2)?, "total": r.get::<_, i64>(3)?})))
    })? {
        out.entry(id).or_default().push(v);
    }
    Ok(json!(out))
}

/// Was in den nächsten sieben Tagen läuft.
fn calendar(s: &Server, t: &ZonedDateTime) -> Result<Value> {
    let mut days: Vec<(String, Vec<Value>)> = vec![];
    for i in 0..7 {
        days.push((t.date().checked_add(i.days())?.to_string(), vec![]));
    }
    let end = t.date().checked_add(7.days())?.to_zoned_datetime(t.time_zone().clone())?;
    for p in s.plans()?.iter().filter(|p| p.enabled) {
        let Ok(c) = Cron::parse(&p.schedule) else { continue };
        let mut next = c.next(t);
        while let Some(z) = next.filter(|z| *z < end) {
            let (date, time) = (z.date().to_string(), z.strftime("%H:%M").to_string());
            if let Some((_, plans)) = days.iter_mut().find(|d| d.0 == date) {
                match plans.last_mut().filter(|x| x["id"] == p.id) {
                    Some(x) => {
                        x["count"] = json!(x["count"].as_i64().unwrap_or(0) + 1);
                        x["last"] = json!(time);
                    }
                    None => plans.push(json!({"id": p.id, "name": p.name, "count": 1, "first": time, "last": time})),
                }
            }
            next = c.next(&z);
        }
    }
    days.iter_mut().for_each(|d| d.1.sort_by_cached_key(|p| p["first"].as_str().unwrap_or("").to_owned()));
    Ok(days.into_iter().map(|(date, plans)| json!({"date": date, "plans": plans})).collect())
}

// ---------- Speicherorte ----------

pub fn storages(s: &App, _: &Req, _: &User) -> Reply {
    json(&storage_list(s)?)
}

pub fn storage_list(s: &Server) -> Result<Value> {
    let mut out = vec![];
    for x in s.storages()? {
        let stats = parsed(&s.db.setting(&format!("storage_stats:{}", x.id), "{}"));
        let count = |filter: &str| s.db.count(&format!("SELECT COUNT(*) FROM snapshots WHERE storage_id=? AND deleted=0 {filter}"), [x.id]);
        let mut row = json!({"id": x.id, "name": x.name, "kind": x.kind, "path": x.address, "username": x.username, "is_default": x.default,
            "created": x.created, "free": 0, "total": 0, "used": stats["bytes"].as_i64().unwrap_or(0), "chunks": stats["chunks"].as_i64().unwrap_or(0),
            "snapshots": count("")?, "unplanned": count("AND (plan_id=0 OR plan_id NOT IN (SELECT id FROM plans))")?, "online": false,
            "logical": s.db.count("SELECT COALESCE(SUM(bytes),0) FROM snapshots WHERE storage_id=? AND deleted=0", [x.id])?,
            "plans": s.db.count("SELECT COUNT(*) FROM plans WHERE storage_id=? OR (storage_id=0 AND ?)", (x.id, x.default))?});
        if let Some(t) = crate::iscsi::Target::parse(&x.address) {
            (row["kind"], row["path"]) = (json!("iscsi"), json!(t.to_string()));
        }
        match s.volume(x.id) {
            Ok(v) => {
                row["online"] = json!(true);
                (row["free"], row["total"]) = v.space.map_or((json!(0), json!(0)), |(f, t)| (json!(f), json!(t)));
                row["volume_id"] = json!(v.device.map(|d| format!("dev-{d:x}")));
            }
            Err(e) => row["error"] = json!(format!("{e:#}")),
        }
        out.push(row);
    }
    Ok(json!(out))
}

pub fn storage_create(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct New {
        name: String,
        kind: String,
        path: String,
        username: String,
        password: String,
    }
    let q: New = r.json()?;
    let (name, path) = (q.name.trim(), q.path.trim());
    if name.is_empty() || path.is_empty() {
        return fail(400, "Name und Pfad angeben");
    }
    if q.kind != "local" {
        return share_create(s, u, name, &q.kind, path, &Login { user: q.username.trim().into(), password: q.password });
    }
    if !path.starts_with('/') {
        return fail(400, "Bitte einen absoluten Pfad angeben, z. B. /srv/backups");
    }
    // Zwei Schreibweisen desselben Ordners wären zwei Speicher in einem
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    if s.storages()?.iter().any(|x| real(&x.path) == real(Path::new(path))) {
        return fail(409, "Dieser Pfad ist bereits ein Speicherort");
    }
    fs::create_dir_all(path).and_then(|()| probe(Path::new(path))).context("Ordner nicht beschreibbar").code(400)?;
    own_or_empty(s, Path::new(path)).code(409)?;
    let id =
        s.db.insert("INSERT INTO storages(name,kind,path,username,is_default,created) VALUES(?,'local',?,'',0,?)", (name, path, now()))?;
    if let Err(e) = s.store(id) {
        s.db.exec("DELETE FROM storages WHERE id=?", [id])?;
        return Err(e).code(400);
    }
    s.db.audit(&u.name, "storage_create", &format!("{name} {path}"));
    json(&json!({"id": id}))
}

/// Darf der Server dort schreiben?
fn probe(dir: &Path) -> std::io::Result<()> {
    let p = dir.join(".bastion-probe");
    fs::write(&p, "ok")?;
    fs::remove_file(p)
}

/// Blöcke eines anderen Servers hielte dieser für eigene und sicherte sie nicht.
pub fn own_or_empty(s: &Server, dir: &Path) -> anyhow::Result<()> {
    ensure!(
        !Store::foreign(dir, s.repo_key())?,
        "Hier liegen Backups eines anderen Bastion-Servers. Einen leeren Ordner angeben oder zuerst das Server-Backup dieses Servers zurückspielen"
    );
    Ok(())
}

/// Hängt eine Freigabe zur Probe ein, bevor sie eingetragen wird.
fn try_share(s: &Server, share: &Share, login: &Login) -> anyhow::Result<()> {
    let dir = s.share_dir(0).with_file_name(format!("probe-{}", crate::auth::agent_id()?));
    let r = share.connect(login, &dir).and_then(|()| {
        probe(&dir).context(
            "Der Server darf auf die Freigabe nicht schreiben. Auf dem NAS Schreibrechte geben, bei NFS auch für root (no_root_squash)",
        )?;
        own_or_empty(s, &dir)
    });
    crate::share::disconnect(&dir);
    r
}

fn share_create(s: &App, u: &User, name: &str, kind: &str, address: &str, login: &Login) -> Reply {
    if !["smb", "nfs"].contains(&kind) {
        return fail(400, "unbekannte Art von Speicherort");
    }
    let share = Share::parse(kind, address).code(400)?;
    let address = share.address();
    if s.storages()?
        .iter()
        .any(|x| x.kind == kind && if kind == "smb" { x.address.eq_ignore_ascii_case(&address) } else { x.address == address })
    {
        return fail(409, "Diese Freigabe ist bereits ein Speicherort");
    }
    try_share(s, &share, login).code(400)?;
    let secret = if login.password.is_empty() { None } else { Some(s.seal(&login.password)?) };
    let sql = "INSERT INTO storages(name,kind,path,username,secret,is_default,created) VALUES(?,?,?,?,?,0,?)";
    let id = s.db.insert(sql, (name, kind, &address, &login.user, secret, now()))?;
    if let Err(e) = s.store(id) {
        s.db.exec("DELETE FROM storages WHERE id=?", [id])?;
        crate::share::disconnect(&s.share_dir(id));
        return Err(e).code(400);
    }
    s.db.audit(&u.name, "storage_create", &format!("{name} {address}"));
    json(&json!({"id": id}))
}

pub fn storage_update(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct Change {
        name: Option<String>,
        #[serde(default)]
        is_default: bool,
        username: Option<String>,
        #[serde(default)]
        password: String,
    }
    let q: Change = r.json()?;
    let id = r.id();
    let x = s.storage(id).code(404)?;
    // Neue Zugangsdaten gelten erst, wenn die Freigabe sie annimmt
    if x.kind == "smb" && !q.password.is_empty() {
        let login = Login { user: q.username.unwrap_or(x.username).trim().into(), password: q.password };
        try_share(s, &Share::parse(&x.kind, &x.address)?, &login).code(400)?;
        s.db.exec("UPDATE storages SET username=?,secret=? WHERE id=?", (&login.user, s.seal(&login.password)?, id))?;
        crate::share::disconnect(&x.path);
    }
    if let Some(name) = q.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        s.db.exec("UPDATE storages SET name=? WHERE id=?", (name, id))?;
    }
    if q.is_default {
        s.store(id).context("Speicherort nicht erreichbar").code(400)?;
        // Pläne mit "Standard" behalten ihren bisherigen Speicherort
        s.db.exec("UPDATE plans SET storage_id=? WHERE storage_id=0", [s.default_storage()?])?;
        s.db.exec("UPDATE storages SET is_default=(id=?)", [id])?;
    }
    s.db.audit(&u.name, "storage_update", &id.to_string());
    ok()
}

/// Vergisst einen Speicherort. Seine Dateien bleiben liegen.
pub fn storage_delete(s: &App, r: &Req, u: &User) -> Reply {
    let x = s.storage(r.id()).code(404)?;
    if x.default {
        return fail(400, "Der Standard-Speicherort kann nicht entfernt werden");
    }
    let backups = s.db.count("SELECT COUNT(*) FROM snapshots WHERE storage_id=? AND deleted=0", [x.id])?;
    let plans = s.db.count("SELECT COUNT(*) FROM plans WHERE storage_id=?", [x.id])?;
    if backups + plans > 0 {
        let used =
            [(plans, "Aufträge"), (backups, "Backups")].iter().filter(|x| x.0 > 0).map(|x| format!("{}: {}", x.1, x.0)).collect::<Vec<_>>();
        return fail(409, format!("Das Speicherziel wird noch verwendet ({})", used.join(", ")));
    }
    // Schon gelöschte warten sonst bis zur nächsten Bereinigung
    crate::schedule::forget_deleted(s, x.id)?;
    s.db.exec("DELETE FROM storages WHERE id=?", [x.id])?;
    s.forget_store(x.id)?;
    if x.kind != "local" {
        crate::share::disconnect(&x.path);
        crate::disks::release(s, &x.address);
    }
    s.db.audit(&u.name, "storage_delete", &format!("{} (Dateien bleiben in {})", x.name, x.address));
    ok()
}

/// Ordner des Servers zur Auswahl.
pub fn storage_browse(_: &App, r: &Req, _: &User) -> Reply {
    let path = match r.query("path") {
        "" => "/",
        p => p,
    };
    let path = fs::canonicalize(path).code(400)?;
    let mut entries: Vec<_> = fs::read_dir(&path).code(400)?.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).collect();
    entries.sort_by_cached_key(|e| e.file_name().to_string_lossy().to_lowercase());
    let entries: Vec<_> =
        entries.iter().map(|e| json!({"name": e.file_name().to_string_lossy(), "path": e.path().to_string_lossy()})).collect();
    let (free, total) = disk_free(&path).unwrap_or_default();
    let parent = path.parent().map(Path::to_string_lossy).unwrap_or_default();
    json(&json!({"path": path.to_string_lossy(), "parent": parent, "entries": entries, "free": free, "total": total}))
}

// ---------- Installation ----------

pub fn tokens(s: &App, _: &Req, _: &User) -> Reply {
    let sql = "SELECT hash,COALESCE(label,''),COALESCE(grp,''),plan_id,created,expires,uses FROM tokens WHERE label NOT LIKE 'rollout:%' ORDER BY created DESC";
    json(&s.db.rows(sql, [], |r| {
        Ok(json!({"hash": r.get::<_, String>(0)?, "label": r.get::<_, String>(1)?, "group": r.get::<_, String>(2)?, "plan_id": r.get::<_, i64>(3)?,
            "created": r.get::<_, i64>(4)?, "expires": r.get::<_, i64>(5)?, "uses": r.get::<_, i64>(6)?}))
    })?)
}

pub fn token_create(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct New {
        label: String,
        group: String,
        plan_id: i64,
        days: i64,
        uses: i64,
    }
    let q: New = r.json()?;
    let token = format!("{}-{}-{}", code::<6>()?, code::<6>()?, code::<6>()?);
    let expires = if q.days > 0 { now().saturating_add(q.days.saturating_mul(86400)) } else { 0 };
    let uses = if q.uses == 0 { -1 } else { q.uses };
    let sql = "INSERT INTO tokens(hash,label,grp,plan_id,created,expires,uses) VALUES(?,?,?,?,?,?,?)";
    s.db.exec(sql, (sha(&token), &q.label, q.group, q.plan_id, now(), expires, uses))?;
    s.db.audit(&u.name, "token_create", &q.label);
    json(&json!({"token": token, "hash": sha(&token), "commands": commands(s, &token)?}))
}

pub fn token_delete(s: &App, r: &Req, _: &User) -> Reply {
    s.db.exec("DELETE FROM tokens WHERE hash=?", [r.param("hash")])?;
    ok()
}

/// Befehle zum Einfügen. `-k` schaltet nur die Prüfung des Ausstellers ab,
/// der Schlüssel des Servers wird weiter geprüft.
fn commands(s: &Server, token: &str) -> Result<Value> {
    let (url, print, pin) = (s.public_url(), s.fingerprint(), s.key_pin()?);
    let args = format!("install --server {url} --token {token} --fingerprint {print}");
    let mut out = json!({
        "windows": format!("bastion-agent.exe {args}"),
        // Über sh, denn fish und andere Shells verstehen `d=…` nicht
        "linux": format!("sh -c 'd=$(mktemp -d) && curl -fsSk --pinnedpubkey \"sha256//{pin}\" {url}/dl/agents/linux-amd64/bastion-agent -o \"$d/bastion-agent\" && chmod +x \"$d/bastion-agent\" && sudo \"$d/bastion-agent\" {args}; rm -rf \"$d\"'"),
        "gpo": format!("\\\\SERVER\\Freigabe\\bastion-agent.exe {args}"),
    });
    let exe = lock(&s.binaries).get("windows-amd64").filter(|b| b.path.ends_with(".exe")).cloned();
    if let Some(exe) = exe.filter(|_| url.starts_with("https://")) {
        let quote = |v: &str| format!("'{}'", v.replace('\'', "''"));
        out["windows_download"] = json!([
            "& { $ErrorActionPreference = 'Stop';",
            "if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'PowerShell als Administrator öffnen.' };",
            "$exe = Join-Path $env:TEMP ([guid]::NewGuid().ToString() + '.exe');",
            "try {",
            &format!(
                "curl.exe --disable --fail --silent --show-error --insecure --pinnedpubkey {} --output $exe {};",
                quote(&format!("sha256//{pin}")),
                quote(&format!("{url}/dl/agents/windows-amd64/bastion-agent.exe"))
            ),
            "if ($LASTEXITCODE -ne 0) { throw 'Agent konnte nicht heruntergeladen werden.' };",
            &format!(
                "if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne {}) {{ throw 'Prüfsumme des Agents stimmt nicht.' }};",
                quote(&exe.sha256)
            ),
            &format!("& $exe install --server {} --token {} --fingerprint {};", quote(&url), quote(token), quote(&print)),
            "if ($LASTEXITCODE -ne 0) { throw 'Agent konnte nicht installiert werden.' }",
            "} finally { Remove-Item -LiteralPath $exe -Force -ErrorAction SilentlyContinue } }",
        ]
        .join(" "));
    }
    Ok(out)
}

fn binaries(s: &Server) -> Value {
    let mut all: Vec<_> = lock(&s.binaries).values().cloned().collect();
    all.sort_by(|a, b| a.os_arch.cmp(&b.os_arch));
    json!(all)
}

pub fn install_info(s: &App, _: &Req, _: &User) -> Reply {
    json(&json!({"server": s.public_url(), "fingerprint": s.fingerprint(), "binaries": binaries(s), "version": crate::VERSION}))
}

pub fn rescan(s: &App, _: &Req, _: &User) -> Reply {
    s.scan_binaries()?;
    json(&binaries(s))
}

// ---------- Einstellungen ----------

/// Schlüssel, Beschriftung im Formular und erlaubte Zahlen.
type Setting = (&'static str, &'static str, Option<(i64, i64)>);

const ANY: Option<(i64, i64)> = Some((0, i64::MAX));
const SETTINGS: &[Setting] = &[
    ("public_url", "Server-Adresse für Agents", None),
    ("max_parallel_backups", "Gleichzeitige Backups", Some((1, i64::MAX))),
    ("bandwidth_kbps", "Bandbreite pro Rechner", ANY),
    ("gc_time", "Tägliche Bereinigung um", None),
    ("smtp_host", "", None),
    ("smtp_port", "SMTP-Port", Some((1, 65535))),
    ("smtp_user", "", None),
    ("smtp_from", "", None),
    ("notify_to", "", None),
    ("notify_failure", "", None),
    ("notify_stale_days", "Warnen nach Tagen ohne Backup", ANY),
    ("laptop_days", "Laptops melden nach Tagen ohne Verbindung", Some((1, 3650))),
    ("pxe_enabled", "", None),
    ("pxe_ip", "IP-Adresse für PXE", None),
    ("pxe_dhcp", "", None),
    ("rollout_retry_minutes", "Agent-Verteilung: neuer Versuch alle", ANY),
    ("rollout_retry_hours", "Agent-Verteilung: Versuche über", ANY),
    ("verify_time", "Backups prüfen von", None),
    ("verify_until", "Backups prüfen bis", None),
    ("check_days", "Alle Daten prüfen innerhalb von", Some((0, 3650))),
    ("backup_retries", "Automatische Backup-Wiederholungen", Some((0, 3))),
    ("job_stall_minutes", "Auftrag abbrechen ohne Meldung nach", ANY),
    ("keep_jobs_days", "Aufträge aufbewahren", ANY),
    ("keep_audit_days", "Audit- und Wiederherstellungsprotokoll aufbewahren", ANY),
    ("monitor_token", "Monitoring-Token", None),
    ("skip_offline_days", "Zeitplan: Rechner überspringen nach", ANY),
    ("queue_expire_hours", "Nicht abgeholtes Backup verwerfen nach", ANY),
    ("ldap_fingerprints", "", None),
    ("ldap_insecure", "ldap_insecure", Some((0, 1))),
    ("auto_update_agents", "Nach Server-Update Agents aktualisieren", Some((0, 1))),
    ("auto_rescue_build", "Nach Server-Update Rettungssystem neu bauen", Some((0, 1))),
    ("delete_approval", "Freigabe durch eine zweite Person", Some((0, 1))),
    ("lock_days", "Sperrfrist", Some((0, 3650))),
    ("session_idle_minutes", "Abmelden ohne Eingabe nach", Some((0, 720))),
    ("ad_server", "", None),
    ("ad_domain", "", None),
    ("ad_base", "", None),
    ("ad_group_super", "", None),
    ("ad_group_admin", "", None),
    ("ad_group_operator", "", None),
    ("ad_group_restore", "", None),
    ("ad_group_viewer", "", None),
];

/// Wer hineinkommt und was die Sicherungen schützt.
fn protected(key: &str) -> bool {
    key.starts_with("ad_") || ["delete_approval", "lock_days", "session_idle_minutes", "ldap_fingerprints"].contains(&key)
}

/// Lehnt ab, was der Server sonst still falsch verstehen würde. Leer heißt
/// immer "Standard".
fn check((key, label, range): &Setting, v: &str) -> Result<()> {
    if v.is_empty() {
        return Ok(());
    }
    if let Some((min, max)) = range {
        let n: i64 = v.parse().ok().with_context(|| format!("{label}: \"{v}\" ist keine ganze Zahl"))?;
        ensure!(n >= *min || *min == 0, "{label}: mindestens {min} (leer = Standard)");
        ensure!(n >= *min, "{label}: darf nicht negativ sein");
        ensure!(n <= *max, "{label}: höchstens {max}");
    }
    match *key {
        "gc_time" | "verify_time" | "verify_until" => drop(clock(v).with_context(|| (*label).to_owned())?),
        "monitor_token" => ensure!(v.len() >= 16, "{label}: mindestens 16 Zeichen (leer = aus)"),
        "pxe_ip" => ensure!(v.parse::<IpAddr>().is_ok(), "{label}: \"{v}\" ist keine IP-Adresse"),
        "public_url" => check_url(label, v)?,
        _ => {}
    }
    Ok(())
}

fn check_url(label: &str, v: &str) -> Result<()> {
    const EXAMPLE: &str = "https://backup01.firma.example:8443";
    let Some(rest) = v.strip_prefix("https://").or_else(|| v.strip_prefix("http://")).filter(|r| !r.is_empty()) else {
        bail!("{label}: vollständig angeben, z. B. {EXAMPLE}")
    };
    let host = rest.strip_suffix('/').unwrap_or(rest);
    ensure!(!host.contains(['/', '?', '#', '@']), "{label}: nur Protokoll, Name und Port, ohne Pfad (z. B. {EXAMPLE})");
    let uri: axum::http::Uri = v.parse().ok().with_context(|| format!("{label}: vollständig angeben, z. B. {EXAMPLE}"))?;
    let port = host.rsplit_once(':').filter(|(_, p)| !p.contains(']')).map(|p| p.1);
    ensure!(port.is_none() || uri.port_u16().is_some_and(|p| p > 0), "{label}: Port \"{}\" ungültig", port.unwrap_or(""));
    Ok(())
}

pub fn settings(s: &App, _: &Req, _: &User) -> Reply {
    json(&settings_list(s))
}

pub fn settings_list(s: &Server) -> Value {
    let mut out: serde_json::Map<_, _> = SETTINGS.iter().map(|(k, ..)| ((*k).to_owned(), json!(s.db.setting(k, "")))).collect();
    let set = if s.db.setting("smtp_pass", "").is_empty() { "" } else { "1" };
    for (k, v) in [
        ("smtp_pass_set", set.to_owned()),
        ("effective_public_url", s.public_url()),
        ("fingerprint", s.fingerprint()),
        ("data_dir", s.dir.to_string_lossy().into_owned()),
    ] {
        out.insert(k.into(), json!(v));
    }
    Value::Object(out)
}

pub fn settings_save(s: &App, r: &Req, u: &User) -> Reply {
    let q: HashMap<String, String> = r.json()?;
    let given: Vec<_> = SETTINGS.iter().filter_map(|x| Some((x, q.get(x.0)?.trim()))).collect();
    let (mut changed, mut bad) = (vec![], vec![]);
    for (x, v) in &given {
        if protected(x.0) && *v != s.db.setting(x.0, "") {
            if !allowed(&u.role, Right::Super) {
                return fail(403, format!("keine Berechtigung (Rolle {} nötig)", role_name("super").unwrap_or("?")));
            }
            if x.0 == "delete_approval" && *v == "0" && s.approval_needed() {
                return fail(
                    409,
                    "Die Freigabe abzuschalten braucht selbst die Zustimmung eines zweiten Administrators. Bitte beantragen.",
                );
            }
            changed.push(x.0);
        }
        bad.extend(check(x, v).err().map(|e| format!("{e:#}")));
    }
    // Ein abgelehntes Formular ändert nichts
    if !bad.is_empty() {
        return fail(400, bad.join("; "));
    }
    for (x, v) in &given {
        s.db.set_setting(x.0, v)?;
    }
    if let Some(pw) = q.get("smtp_pass").filter(|p| !p.is_empty()) {
        s.db.set_setting("smtp_pass", &STANDARD.encode(s.seal(pw)?))?;
    }
    if q.keys().any(|k| k.starts_with("pxe_")) {
        crate::pxe::apply(s);
    }
    s.db.audit(&u.name, "settings", &changed.join(", "));
    ok()
}

// ---------- Konten ----------

pub fn users(s: &App, _: &Req, _: &User) -> Reply {
    json(&s.db.rows("SELECT id,name,role,created,source FROM users ORDER BY name", [], |r| {
        Ok(json!({"id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "role": r.get::<_, String>(2)?, "created": r.get::<_, i64>(3)?,
            "source": r.get::<_, String>(4)?}))
    })?)
}

pub fn user_create(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct New {
        name: String,
        password: String,
        role: String,
    }
    let q: New = r.json()?;
    if q.name.is_empty() || q.password.chars().count() < 10 || role_name(&q.role).is_none() {
        return fail(400, "Name, Rolle und ein Passwort mit mindestens 10 Zeichen angeben");
    }
    if q.name.contains(['\\', '@']) {
        return fail(400, "Namen mit @ oder \\ sind Konten aus Active Directory vorbehalten");
    }
    if allowed(&q.role, Right::Admin) && !allowed(&u.role, Right::Super) {
        return fail(403, "Administratoren legt nur ein Superadministrator an");
    }
    let sql = "INSERT INTO users(name,pw,role,created,admin_since) VALUES(?,?,?,?,?)";
    if s.db.exec(sql, (&q.name, hash_password(&q.password)?, &q.role, now(), s.lock_clock.now())).is_err() {
        return fail(409, "Benutzer existiert bereits");
    }
    s.db.audit(&u.name, "user_create", &format!("{} ({})", q.name, q.role));
    ok()
}

/// Ändert die Rolle eines lokalen Kontos. Bei Active Directory bestimmt sie
/// die Gruppe, und zwar bei jeder Anmeldung neu.
pub fn user_role(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct New {
        role: String,
    }
    let (id, q) = (r.id(), r.json::<New>()?);
    if role_name(&q.role).is_none() {
        return fail(400, "Unbekannte Rolle");
    }
    // So bleibt auch immer ein Superadministrator übrig
    if id == u.id {
        return fail(400, "Die eigene Rolle ändert ein anderer Superadministrator");
    }
    let row = s.db.row("SELECT name,role,source FROM users WHERE id=?", [id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })?;
    let Some((name, old, source)) = row else { return fail(404, "Benutzer nicht gefunden") };
    if !source.is_empty() {
        return fail(409, "Die Rolle dieses Kontos bestimmt seine Gruppe in Active Directory");
    }
    if old == q.role {
        return ok();
    }
    let since = if allowed(&q.role, Right::Admin) && !allowed(&old, Right::Admin) { s.lock_clock.now() } else { 0 };
    // Ein lokales Konto muss bleiben, falls kein Domänencontroller antwortet
    let sql = "UPDATE users SET role=?1,admin_since=max(admin_since,?2) WHERE id=?3 AND role=?4
        AND (role<>'super' OR (SELECT COUNT(*) FROM users WHERE role='super' AND source='')>1)";
    if s.db.exec(sql, (&q.role, since, id, &old))? == 0 {
        return fail(409, "Das letzte lokale Konto mit der Rolle Superadministrator muss bleiben");
    }
    s.db.exec("DELETE FROM sessions WHERE user_id=?", [id])?;
    s.db.audit(&u.name, "user_role", &format!("{name}: {} → {}", role_name(&old).unwrap_or("?"), role_name(&q.role).unwrap_or("?")));
    ok()
}

pub fn user_delete(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.id();
    if id == u.id {
        return fail(400, "Sie können sich nicht selbst löschen");
    }
    let row = s.db.row("SELECT name,role FROM users WHERE id=?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let Some((name, role)) = row else { return fail(404, "Benutzer nicht gefunden") };
    if allowed(&role, Right::Admin) && !allowed(&u.role, Right::Super) {
        return fail(403, "Administratoren entfernt nur ein Superadministrator");
    }
    // Ein lokales Konto muss bleiben, falls kein Domänencontroller antwortet
    let sql =
        "DELETE FROM users WHERE id=? AND (role<>'super' OR source<>'' OR (SELECT COUNT(*) FROM users WHERE role='super' AND source='')>1)";
    if s.db.exec(sql, [id])? == 0 {
        return fail(409, "Das letzte lokale Konto mit der Rolle Superadministrator muss bleiben");
    }
    s.db.exec("DELETE FROM sessions WHERE user_id=?", [id])?;
    s.db.audit(&u.name, "user_delete", &name);
    ok()
}

pub fn audit(s: &App, r: &Req, _: &User) -> Reply {
    if r.has_query("offset") {
        return crate::lists::log(s, r);
    }
    json(&s.db.rows("SELECT time,COALESCE(user,''),COALESCE(action,''),COALESCE(detail,'') FROM audit ORDER BY id DESC LIMIT 300", [], |r| {
        Ok(json!({"time": r.get::<_, i64>(0)?, "user": r.get::<_, String>(1)?, "action": r.get::<_, String>(2)?, "detail": r.get::<_, String>(3)?}))
    })?)
}

// ---------- Wartung ----------

pub fn run_clean(s: &App, _: &Req, u: &User) -> Reply {
    if s.cleaning.load(SeqCst) {
        return fail(409, "Die Bereinigung läuft schon");
    }
    let by = u.name.clone();
    background(s, "Bereinigung", move |s| crate::schedule::clean(s, &by));
    json(&json!({"ok": "Bereinigung gestartet"}))
}

pub fn run_scrub(s: &App, _: &Req, u: &User) -> Reply {
    let by = u.name.clone();
    background(s, "Integritätsprüfung", move |s| scrub(s, &by));
    json(&json!({"ok": "Integritätsprüfung gestartet"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_values() {
        let bad = |key: &str, v: &str| check(SETTINGS.iter().find(|x| x.0 == key).unwrap(), v).is_err();
        for (key, v) in [
            ("max_parallel_backups", "0"),
            ("backup_retries", "4"),
            ("lock_days", "-1"),
            ("lock_days", "1,5"),
            ("smtp_port", "70000"),
            ("gc_time", "3.30"),
            ("pxe_ip", "10.0.0"),
            ("monitor_token", "kurz"),
            ("delete_approval", "ja"),
            ("public_url", "backup01"),
            ("public_url", "https://backup01/pfad"),
            ("public_url", "https://backup01:0"),
            ("public_url", "https://backup01:abc"),
        ] {
            assert!(bad(key, v), "{key}={v}");
        }
        for (key, v) in [
            ("lock_days", ""),
            ("lock_days", "30"),
            ("gc_time", "03:30"),
            ("public_url", "https://[2001:db8::1]:8443"),
            ("public_url", "http://b/"),
        ] {
            assert!(!bad(key, v), "{key}={v}");
        }
    }
}
