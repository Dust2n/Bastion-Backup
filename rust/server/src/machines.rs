//! Rechner und VMs in der Oberfläche.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::jobs::{self, BACKUP, BackupParams, ONLINE, UNINSTALL, UPDATE, VM};
use crate::plans::list;
use crate::snapshots::check_note;
use crate::state::{Binary, Server, lock};
use crate::vmware;
use anyhow::{Context, Result, bail};
use bastion_core::model::{Volume, nullable};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Kennzeichnet Updates für einen Klon. Das Original darf sie nicht schließen.
pub const CLONE_UPDATER: &str = "Klon-Erkennung";

const MAX_VMS: usize = 5000;
/// VMs, die es nicht mehr gibt und die niemand mehr braucht.
const UNUSED: &str = "gone>0 AND gone<=? AND NOT EXISTS (SELECT 1 FROM plan_targets WHERE target='vm:'||vms.agent_id||':'||vms.id)
    AND NOT EXISTS (SELECT 1 FROM snapshots s WHERE s.agent_id=vms.agent_id AND s.kind='vm' AND s.deleted=0 AND instr(s.data,vms.id)>0)";

/// Der Cluster eines Hosts, leer ohne. Bei ESXi sind es die Hosts eines vCenters.
const CLUSTER: &str = "COALESCE(NULLIF(json_extract(NULLIF(vm_target,''),'$.cluster_id'),''),
    NULLIF(json_extract(NULLIF(vm_target,''),'$.cluster'),''),'vcenter '||NULLIF(json_extract(NULLIF(vm_target,''),'$.vcenter'),''),'')";

/// Hosts, zwischen denen eine VM umziehen kann. Einem ESXi-Host ist nicht immer
/// anzusehen, wer zu ihm gehört, aber die Kennung einer VM ist dort eindeutig.
fn realm() -> String {
    format!("CASE WHEN json_extract(NULLIF(vm_target,''),'$.kind')='vmware' THEN 'vmware' ELSE {CLUSTER} END")
}

impl Binary {
    pub fn update_params(&self) -> Value {
        let path = format!("/api/agent/download/{}", self.path);
        json!({"version": self.version, "path": path, "sha256": self.sha256, "signature": self.signature})
    }
}

// ---------- Laufwerke ----------

/// `f:\` und `F:` sind dasselbe Laufwerk, `/data/` und `/data` derselbe Ordner.
fn norm(os: &str, key: &str) -> String {
    let key = key.trim();
    if os == "windows" {
        let drive = key.trim_end_matches('*').trim_end_matches(['\\', '/']);
        return if drive.len() == 2 && drive.ends_with(':') { drive.to_uppercase() } else { key.to_uppercase() };
    }
    match key.trim_end_matches('/') {
        "" if key.starts_with('/') => "/".into(),
        k => k.into(),
    }
}

fn items<'a>(v: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    v[k].as_array().into_iter().flatten()
}

/// Gesicherte Laufwerke eines Rechners, in der Reihenfolge der Platten.
pub fn volumes(layout: &str) -> Vec<Value> {
    let Ok(m) = serde_json::from_str::<Value>(layout) else { return vec![] };
    let os = m["os"].as_str().unwrap_or("");
    let mut out = vec![];
    for d in items(&m, "disks") {
        for p in items(d, "partitions").flat_map(|p| std::iter::once(p).chain(items(p, "children"))) {
            let text = |k: &str| p[k].as_str().unwrap_or("");
            if text("volume").is_empty() {
                continue;
            }
            // ohne diese startet das wiederhergestellte System nicht
            let mount = os != "windows" && ["/", "/boot", "/boot/efi", "/efi", "/usr", "/var"].contains(&&*norm(os, text("mount")));
            let required = ["system", "boot", "esp"].contains(&text("role")) || mount;
            out.push(json!({"key": text("volume"), "label": text("label"), "fs": text("fs"), "size": p["size"], "used": p["used"],
                "disk": d["number"], "disk_model": d["model"], "system_disk": d["system"], "required": required}));
        }
    }
    out
}

// ---------- VMs ----------

/// Speichert die VMs, die ein Host meldet.
pub fn save_vms(s: &Server, agent: &str, vms: &[Value]) -> Result<()> {
    let t = now();
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    let mut seen = HashSet::new();
    for vm in vms.iter().take(MAX_VMS) {
        let text = |k: &str| vm[k].as_str().unwrap_or("");
        let id = text("id");
        if id.is_empty() || id.len() > 200 {
            continue;
        }
        // Eine ausgeschaltete VM nennt ihr Betriebssystem nicht: dann gilt das letzte
        tx.prepare_cached(
            "INSERT INTO vms(agent_id,id,name,state,data,seen,gone) VALUES(?,?,?,?,?,?,0)
             ON CONFLICT(agent_id,id) DO UPDATE SET name=excluded.name,state=excluded.state,
             data=json_patch(json_object('os_name',json_extract(vms.data,'$.os_name')),excluded.data),seen=excluded.seen,gone=0",
        )?
        .execute((agent, id, text("name"), text("state"), vm.to_string(), t))?;
        seen.insert(id);
    }
    let known: Vec<String> =
        tx.prepare("SELECT id FROM vms WHERE agent_id=? AND gone=0")?.query_map([agent], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for id in known.iter().filter(|id| !seen.contains(id.as_str())) {
        tx.execute("UPDATE vms SET gone=? WHERE agent_id=? AND id=?", (t, agent, id))?;
    }
    if tx.query_row("SELECT COUNT(*) FROM vms WHERE agent_id=?", [agent], |r| r.get::<_, i64>(0))? > 2 * MAX_VMS as i64 {
        tx.execute(&format!("DELETE FROM vms WHERE {UNUSED} AND agent_id=?"), (t, agent))?;
    }
    let moved = follow(&tx, t)?;
    tx.commit()?;
    drop(c);
    if !moved.is_empty() {
        moved.iter().for_each(|m| s.db.audit("-", "vm_moved", m));
        s.follow_backups()?;
    }
    Ok(())
}

/// Der andere Host im selben Verbund, der diese VM jetzt meldet. Solange der
/// alte sie auch noch nennt, steht der Umzug nicht fest.
pub fn moved_to(s: &Server, old: &str, name: &str) -> Result<Option<String>> {
    let sql = format!(
        "WITH m AS (SELECT id,{} realm FROM agents WHERE removed=0 AND imported=0)
        SELECT n.agent_id FROM m a JOIN m b ON b.realm=a.realm AND b.id<>a.id JOIN vms n ON n.agent_id=b.id
        WHERE a.id=?1 AND a.realm<>'' AND n.gone=0 AND n.name=?2 AND NOT EXISTS(SELECT 1 FROM vms WHERE agent_id=?1 AND gone=0 AND name=?2)
        ORDER BY n.seen DESC LIMIT 1",
        realm()
    );
    Ok(s.db.get(&sql, (old, name))?)
}

/// Zieht eine VM im Cluster auf einen anderen Host um, gehen ihre Aufträge und
/// Starttests mit. Ein Host, der noch antwortet, meldet selbst, dass sie weg
/// ist. Von einem ausgefallenen kommt das nie, dann muss der Cluster stimmen:
/// Sonst könnte es auch eine Kopie sein.
fn follow(tx: &Connection, t: i64) -> Result<Vec<String>> {
    let sql = format!(
        "WITH m AS (SELECT id,hostname,last_seen,{CLUSTER} c,{} realm FROM agents WHERE removed=0 AND imported=0)
        SELECT o.agent_id,o.id,n.agent_id,n.name||': '||a.hostname||' → '||b.hostname
        FROM m a JOIN m b ON b.realm=a.realm AND b.id<>a.id JOIN vms o ON o.agent_id=a.id JOIN vms n ON n.agent_id=b.id AND n.id=o.id
        WHERE a.realm<>'' AND n.gone=0 AND (o.gone>0 OR (a.c<>'' AND b.c=a.c AND a.last_seen<? AND o.seen<n.seen)) ORDER BY n.seen DESC",
        realm()
    );
    let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?));
    let all: Vec<_> = tx.prepare(&sql)?.query_map([t - ONLINE], row)?.collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (old, id, new, text) in all {
        // Bei mehreren Treffern gilt der Host, der sie zuletzt gemeldet hat
        if tx.execute("DELETE FROM vms WHERE agent_id=? AND id=?", [&old, &id])? == 0 {
            continue;
        }
        let (from, to) = (format!("vm:{old}:{id}"), format!("vm:{new}:{id}"));
        tx.execute(
            "INSERT OR IGNORE INTO plan_targets(plan_id,target) SELECT DISTINCT plan_id,?1 FROM plan_targets p WHERE target IN (?2,?3)
            AND NOT EXISTS (SELECT 1 FROM plan_targets WHERE plan_id=p.plan_id AND target=?4)",
            [&to, &from, &format!("vm:{old}:*"), &format!("vm:{new}:*")],
        )?;
        tx.execute("DELETE FROM plan_targets WHERE target=?", [&from])?;
        tx.execute("UPDATE OR REPLACE boot_rules SET source=? WHERE source=? AND vm=?", [&new, &old, &id])?;
        out.push(text);
    }
    Ok(out)
}

/// Wo die VMs heute laufen. Backups liegen unter dem Host, der sie gemacht hat.
struct Homes {
    /// Host → `realm()`
    realm: HashMap<String, String>,
    /// Host und VM
    here: HashSet<(String, String)>,
    /// `realm()` und VM → Host
    at: HashMap<(String, String), String>,
}

impl Homes {
    fn load(s: &Server) -> Result<Self> {
        let sql = format!("SELECT id,{} r FROM agents WHERE imported=0 AND r<>''", realm());
        let realm: HashMap<String, String> = s.db.rows(&sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
        let sql = "SELECT agent_id,id FROM vms WHERE gone=0 AND agent_id IN (SELECT id FROM agents WHERE removed=0) ORDER BY seen";
        let here: Vec<(String, String)> = s.db.rows(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let at = here.iter().filter_map(|(h, id)| Some(((realm.get(h)?.clone(), id.clone()), h.clone()))).collect();
        Ok(Self { realm, here: here.into_iter().collect(), at })
    }

    fn of(&self, host: String, id: &str) -> String {
        if self.here.contains(&(host.clone(), id.to_owned())) {
            return host;
        }
        let moved = self.realm.get(&host).and_then(|c| self.at.get(&(c.clone(), id.to_owned())));
        moved.cloned().unwrap_or(host)
    }

    /// Hosts, unter denen Backups der VMs von `host` liegen können.
    fn sources<'a>(&'a self, host: &'a str) -> Vec<&'a str> {
        let c = self.realm.get(host);
        let others = self.realm.iter().filter(|(h, x)| Some(*x) == c && *h != host).map(|(h, _)| &**h);
        std::iter::once(host).filter(|h| !h.is_empty()).chain(others).collect()
    }
}

/// Hosts ohne VMs, während andere im selben Cluster welche haben.
pub fn idle_hosts(s: &Server) -> Result<HashSet<String>> {
    let sql = format!(
        "WITH m AS (SELECT id,{CLUSTER} c,EXISTS(SELECT 1 FROM vms WHERE agent_id=agents.id AND gone=0) busy
            FROM agents WHERE removed=0 AND imported=0)
        SELECT id FROM m WHERE NOT busy AND c<>'' AND c IN (SELECT c FROM m WHERE busy)"
    );
    Ok(s.db.column::<String>(&sql, [])?.into_iter().collect())
}

/// Vergisst VMs, die seit 90 Tagen weg sind.
pub fn prune_vms(s: &Server) -> Result<()> {
    s.db.exec(&format!("DELETE FROM vms WHERE {UNUSED}"), [now() - 90 * 86400])?;
    Ok(())
}

#[derive(Serialize, Clone)]
pub struct VmBackup {
    pub snapshot_id: String,
    time: i64,
    plan_id: i64,
    plan_name: String,
    consistency: String,
    size: i64,
    /// Nur bei einer einzigen VM im Backup, der Agent zählt alle zusammen.
    new_bytes: Option<i64>,
    keep: bool,
    note: String,
    #[serde(skip)]
    pub name: String,
    #[serde(skip)]
    pub broken: bool,
}

/// Sicherungen je Host und VM, die neueste zuerst. Sie stehen dort, wo die VM
/// heute läuft.
pub fn vm_backups(s: &Server, agent: &str) -> Result<HashMap<(String, String), Vec<VmBackup>>> {
    #[derive(Deserialize)]
    struct Data {
        #[serde(deserialize_with = "nullable")]
        volumes: Vec<Volume>,
    }
    let sql =
        "SELECT s.agent_id,s.id,s.time,s.plan_id,COALESCE(p.name,''),s.keep,s.data,s.damaged=1 OR (s.verified>0 AND s.verify_ok=0),s.note
        FROM snapshots s LEFT JOIN plans p ON p.id=s.plan_id
        WHERE s.kind='vm' AND s.deleted=0 AND (?1='[]' OR s.agent_id IN (SELECT value FROM json_each(?1))) ORDER BY s.time DESC, s.rowid DESC";
    let homes = Homes::load(s)?;
    let rows = s.db.rows(sql, [json!(homes.sources(agent)).to_string()], |r| {
        let b = VmBackup {
            snapshot_id: r.get(1)?,
            time: r.get(2)?,
            plan_id: r.get(3)?,
            plan_name: r.get(4)?,
            keep: r.get(5)?,
            broken: r.get(7)?,
            note: r.get(8)?,
            consistency: String::new(),
            size: 0,
            new_bytes: None,
            name: String::new(),
        };
        Ok((r.get::<_, String>(0)?, b, r.get::<_, String>(6)?))
    })?;
    let mut out: HashMap<_, Vec<_>> = HashMap::new();
    for (host, b, data) in rows {
        let Ok(d) = serde_json::from_str::<Data>(&data) else { continue };
        let alone = d.volumes.len() == 1;
        for v in d.volumes.into_iter().filter(|v| v.fs == "hyperv" && !v.root.is_empty()) {
            let consistency = v.snapshot.trim_start_matches("hyperv-").to_owned();
            let home = homes.of(host.clone(), &v.root);
            if !agent.is_empty() && home != agent {
                continue;
            }
            out.entry((home, v.root)).or_default().push(VmBackup {
                consistency,
                size: v.size,
                new_bytes: alone.then_some(v.new_bytes),
                name: v.key,
                ..b.clone()
            });
        }
    }
    Ok(out)
}

fn mac(m: &str) -> String {
    m.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_uppercase()
}

/// Betriebssysteme der Agents in VMs, nach der Adresse ihrer Netzwerkkarten.
fn guests(s: &Server) -> Result<HashMap<String, String>> {
    let sql = "SELECT COALESCE(macs,'[]'),COALESCE(NULLIF(os_version,''),os) FROM agents
        WHERE removed=0 AND imported=0 AND COALESCE(json_extract(NULLIF(hardware,''),'$.virtual'),'')<>''";
    let all = s.db.rows(sql, [], |r| Ok((list(&r.get::<_, String>(0)?), r.get::<_, String>(1)?)))?;
    Ok(all.into_iter().flat_map(|(macs, os)| macs.into_iter().map(move |m| (mac(&m), os.clone()))).collect())
}

/// VMs je Host, nach Namen geordnet. Gelöschte nur, wenn es
/// Sicherungen gibt.
fn vms(s: &Server, agent: &str) -> Result<HashMap<String, Vec<Value>>> {
    let (mut backups, guests) = (vm_backups(s, agent)?, guests(s)?);
    let sql = "SELECT agent_id,id,name,COALESCE(state,''),data,seen,gone FROM vms WHERE ?1='' OR agent_id=?1";
    let rows = s.db.rows(sql, [agent], |r| {
        let vm: Value = serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default();
        let size: i64 = items(&vm, "disks").filter_map(|d| d["size"].as_i64()).sum();
        let os = items(&vm, "nics").find_map(|n| guests.get(&mac(n["mac"].as_str()?)));
        let os = os.map_or(vm["os_name"].as_str().unwrap_or(""), |o| o);
        Ok(json!({"os": os, "agent_id": r.get::<_, String>(0)?, "id": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
            "state": r.get::<_, String>(3)?, "node": vm["node"], "generation": vm["generation"], "cpus": vm["cpus"], "memory": vm["memory_startup"],
            "macs": items(&vm, "nics").filter_map(|n| n["mac"].as_str()).collect::<Vec<_>>(), "disks": items(&vm, "disks").count(), "disk_bytes": size, "seen": r.get::<_, i64>(5)?, "gone": r.get::<_, i64>(6)?}))
    })?;
    let mut out: HashMap<String, Vec<Value>> = HashMap::new();
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_owned();
    for v in rows {
        let b = backups.remove(&(text(&v, "agent_id"), text(&v, "id"))).unwrap_or_default();
        if v["gone"] == 0 || !b.is_empty() {
            out.entry(text(&v, "agent_id")).or_default().push(with_backups(v, &b));
        }
    }
    for ((host, id), b) in backups {
        let v =
            json!({"agent_id": host, "id": id, "name": b[0].name, "state": "", "disks": 0, "disk_bytes": 0, "seen": 0, "gone": b[0].time});
        out.entry(host).or_default().push(with_backups(v, &b));
    }
    out.values_mut().for_each(|l| l.sort_by_cached_key(|v| text(v, "name").to_lowercase()));
    Ok(out)
}

/// Name jeder VM und ob es Sicherungen von ihr gibt.
pub fn vm_names(s: &Server) -> Result<HashMap<(String, String), (String, bool)>> {
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_owned();
    let all = vms(s, "")?.into_values().flatten();
    Ok(all.map(|v| ((text(&v, "agent_id"), text(&v, "id")), (text(&v, "name"), v["backups"] != 0))).collect())
}

/// Eine VM mit ihren Einstellungen und Sicherungen.
pub fn vm(s: &App, r: &Req, _: &User) -> Reply {
    let (host, id) = (r.param("id"), r.param("vm"));
    let sql = "SELECT hostname,last_seen,removed,COALESCE(grp,'') FROM agents WHERE id=?";
    let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?));
    let Some((name, seen, removed, group)) = s.db.row(sql, [host], row)? else { return fail(404, "Rechner nicht gefunden") };
    let Some(vm) = vms(s, host)?.remove(host).into_iter().flatten().find(|v| v["id"] == id) else {
        return fail(404, "VM nicht gefunden");
    };
    let data: Option<String> = s.db.get("SELECT data FROM vms WHERE agent_id=? AND id=?", [host, id])?;
    let info: Value = data.and_then(|d| serde_json::from_str(&d).ok()).unwrap_or_default();
    let backups = vm_backups(s, host)?.remove(&(host.to_owned(), id.to_owned())).unwrap_or_default();
    let vm_name = vm["name"].as_str().unwrap_or("");
    let mut plans = vec![];
    for p in s.plans()?.iter().filter(|_| vm["gone"] == 0 && removed == 0) {
        if p.has_vm(host, id, vm_name, &group) {
            let paths = if p.kind == "image" { vec![vm_name.to_owned()] } else { p.paths.clone() };
            plans.push(json!({"id": p.id, "name": p.name, "paths": paths}));
        }
    }
    let filter = "WHERE j.agent_id=? AND j.type='backup' AND json_extract(j.params,'$.kind')='vm'";
    json(&json!({"host": {"id": host, "hostname": name, "online": now() - seen < ONLINE && removed == 0, "removed": removed}, "vm": vm,
        "info": info, "backups": backups, "plans": plans, "jobs": jobs::query(s, filter, &[&host], 20)?}))
}

fn with_backups(mut v: Value, b: &[VmBackup]) -> Value {
    v["backups"] = json!(b.len());
    v["last_backup"] = json!(b.first().map_or(0, |b| b.time));
    v["last_size"] = json!(b.first().map_or(0, |b| b.size));
    if let Some(b) = b.first() {
        v["consistency"] = json!(b.consistency);
        v["broken"] = json!(b.broken);
        if v["disk_bytes"] == 0 {
            v["disk_bytes"] = json!(b.size);
        }
    }
    v
}

// ---------- Rechner ----------

/// Laptops sind oft lange nicht verbunden, ohne dass etwas fehlt. Ohne
/// eingestellte Geräteart zählt, was der Agent erkannt hat.
pub const LAPTOPS: &str = "(SELECT id FROM agents WHERE machine_type='laptop'
    OR (machine_type='' AND json_extract(NULLIF(hardware,''),'$.laptop')=1))";

/// Echte Rechner, also keine VMs. Auch hier geht die eingestellte Geräteart vor.
const PHYSICAL: &str = "(SELECT id FROM agents WHERE machine_type IN ('server','pc','laptop')
    OR (machine_type='' AND COALESCE(hardware,'') LIKE '{%' AND COALESCE(json_extract(NULLIF(hardware,''),'$.virtual'),'')=''))";

/// Fristen, nach denen ein fehlendes Backup oder ein Laptop ohne Verbindung
/// gemeldet wird, als Zeitpunkte. Ein Laptop hat für beides dieselbe Frist.
pub struct Limits {
    pub stale_days: i64,
    pub laptop_days: i64,
    /// Ältere Backups sind überfällig. 1: nur ganz ohne Backup.
    pub backup: i64,
    pub laptop_backup: i64,
    pub laptop_seen: i64,
}

impl Server {
    pub fn limits(&self) -> Limits {
        let (stale, laptop) = (self.db.setting_int("notify_stale_days", 3), self.db.setting_int("laptop_days", 14).max(1));
        let before = |days: i64| if stale > 0 { now() - days * 86400 } else { 1 };
        Limits {
            stale_days: stale,
            laptop_days: laptop,
            backup: before(stale),
            laptop_backup: before(stale.max(laptop)),
            laptop_seen: now() - laptop * 86400,
        }
    }

    pub fn is_laptop(&self, agent: &str) -> Result<bool> {
        Ok(self.db.count(&format!("SELECT COUNT(*) FROM agents WHERE id=? AND id IN {LAPTOPS}"), [agent])? > 0)
    }

    /// Laptops, die sich länger als erlaubt nicht gemeldet haben.
    pub fn lost_laptops(&self) -> Result<Vec<(String, i64)>> {
        let sql = format!(
            "SELECT hostname,last_seen FROM agents WHERE removed=0 AND imported=0 AND last_seen<? AND id IN {LAPTOPS} ORDER BY hostname"
        );
        Ok(self.db.rows(&sql, [self.limits().laptop_seen], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }
}

const AGENT: &str = "SELECT a.id,a.hostname,COALESCE(a.os,''),a.os_version,COALESCE(a.arch,''),COALESCE(a.version,''),COALESCE(a.ips,'[]'),COALESCE(a.grp,''),
    a.last_seen,COALESCE((SELECT MAX(time) FROM snapshots WHERE agent_id=a.id AND deleted=0),0),
    (SELECT COUNT(*) FROM snapshots WHERE agent_id=a.id AND deleted=0),
    COALESCE((SELECT status FROM jobs WHERE agent_id=a.id AND type='backup' AND status NOT IN ('queued','running') ORDER BY id DESC LIMIT 1),''),
    COALESCE((SELECT type FROM jobs WHERE agent_id=a.id AND status IN ('running','waiting') LIMIT 1),''),
    a.removed,a.machine_type,COALESCE(a.vm_target,'')<>'',COALESCE(a.layout,''),COALESCE(a.imported,0)<>0,
    COALESCE(a.proxy,''),COALESCE((SELECT hostname FROM agents p WHERE p.id=a.proxy),CASE WHEN a.proxy='@server' THEN 'Bastion-Server' ELSE '' END),
    COALESCE(a.macs,'[]'),COALESCE((SELECT MAX(time) FROM snapshots WHERE agent_id=a.id AND deleted=0 AND kind='image'),0),
    COALESCE((SELECT bytes FROM snapshots WHERE agent_id=a.id AND deleted=0 ORDER BY time DESC,rowid DESC LIMIT 1),0),
    COALESCE(NULLIF(json_extract(NULLIF(a.vm_target,''),'$.cluster_id'),''),json_extract(NULLIF(a.vm_target,''),'$.cluster'),''),
    COALESCE(json_extract(NULLIF(a.vm_target,''),'$.cluster'),''),COALESCE(a.hardware,''),
    COALESCE(json_extract(NULLIF(a.vm_target,''),'$.nodes'),'') FROM agents a";

/// Die ESXi-Hosts eines vCenters. Was sie für neue VMs bieten, steht bei den
/// Zielen.
fn nodes(json: &str) -> Option<Vec<Value>> {
    let mut all: Vec<Value> = serde_json::from_str(json).ok()?;
    for n in all.iter_mut().filter_map(Value::as_object_mut) {
        ["storages", "bridges", "memory", "memory_max"].iter().for_each(|k| drop(n.remove(*k)));
    }
    Some(all)
}

fn agents(s: &Server, id: &str, vms: &HashMap<String, Vec<Value>>) -> Result<Vec<Value>> {
    let plans = s.plan_names()?;
    let laptops: HashSet<String> = s.db.column(&format!("SELECT id FROM {LAPTOPS}"), [])?.into_iter().collect();
    let physical: HashSet<String> = s.db.column(&format!("SELECT id FROM {PHYSICAL}"), [])?.into_iter().collect();
    let limit = s.limits().laptop_seen;
    let sql = format!("{AGENT} WHERE ?1='' OR a.id=?1 ORDER BY a.removed>0, lower(a.hostname)");
    Ok(s.db.rows(&sql, [id], |r| {
        let text = |i| r.get::<_, String>(i);
        let (id, os, arch, version) = (text(0)?, text(2)?, text(4)?, text(5)?);
        let (seen, removed, imported) = (r.get::<_, i64>(8)?, r.get::<_, i64>(13)?, r.get::<_, bool>(17)?);
        let (online, laptop) = (now() - seen < ONLINE && removed == 0, laptops.contains(&id));
        // Unterscheidet gleichnamige Systeme im Rettungssystem
        let device = crate::restores::hardware_line(&serde_json::from_str(&text(25)?).unwrap_or_default());
        Ok(json!({"id": id, "hostname": text(1)?, "device": device, "os": os, "os_version": text(3)?, "arch": arch, "version": version, "ips": list(&text(6)?),
            "group": text(7)?, "last_seen": seen, "online": online, "physical": physical.contains(&id), "laptop": laptop, "away": laptop && !online && seen >= limit, "last_backup": r.get::<_, i64>(9)?,
            "snapshots": r.get::<_, i64>(10)?, "last_status": text(11)?, "running": text(12)?, "removed": removed,
            "cluster_id": text(23)?, "cluster_name": text(24)?, "nodes": nodes(&text(26)?), "machine_type": text(14)?, "hypervisor": r.get::<_, bool>(15)?, "volumes": volumes(&text(16)?), "imported": imported,
            "proxy": text(18)?, "proxy_host": text(19)?, "macs": list(&text(20)?), "last_image": r.get::<_, i64>(21)?, "last_size": r.get::<_, i64>(22)?, "plans": plans.get(&id), "vms": vms.get(&id).map_or(&[][..], |v| v),
            "update_available": !imported && s.update_for(&os, &arch, &version).is_some()}))
    })?)
}

/// Letzte Sicherung jedes Rechners und jeder VM. Eine Sicherung der VMs
/// schützt nur die VMs, nicht ihren Host.
pub fn health(s: &Server, vms: &HashMap<String, Vec<Value>>) -> Result<Vec<Value>> {
    let sql = "SELECT a.id,a.hostname,COALESCE(b.time,0),COALESCE(b.damaged=1 OR (b.verified>0 AND b.verify_ok=0),0)
        FROM agents a LEFT JOIN snapshots b ON b.id=(SELECT id FROM snapshots
        WHERE agent_id=a.id AND deleted=0 AND kind<>'vm' ORDER BY time DESC,rowid DESC LIMIT 1) WHERE a.removed=0 ORDER BY lower(a.hostname)";
    let hosts = s.db.rows(sql, [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, bool>(3)?)))?;
    let mut out = vec![];
    for (id, host, last, broken) in hosts {
        out.push(json!({"agent_id": id, "name": host, "last": last, "broken": broken}));
        for v in vms.get(&id).into_iter().flatten().filter(|v| v["gone"] == 0) {
            out.push(json!({"agent_id": id, "vm_id": v["id"], "host": host, "name": v["name"], "last": v["last_backup"], "broken": v["broken"] == true}));
        }
    }
    Ok(out)
}

pub fn all_health(s: &Server) -> Result<Vec<Value>> {
    health(s, &vms(s, "")?)
}

/// Alle Rechner und ihr Zustand.
pub fn overview(s: &Server) -> Result<(Vec<Value>, Vec<Value>)> {
    let vms = vms(s, "")?;
    Ok((agents(s, "", &vms)?, health(s, &vms)?))
}

pub fn all(s: &App, r: &Req, _: &User) -> Reply {
    let vms = vms(s, "")?;
    let out = agents(s, "", &vms)?;
    if r.query("health") != "1" {
        return json(&out);
    }
    json(&json!({"agents": out, "health": health(s, &vms)?, "at": now(), "stale_days": s.db.setting_int("notify_stale_days", 3)}))
}

pub fn one(s: &App, r: &Req, _: &User) -> Reply {
    let id = r.param("id");
    let vms = vms(s, id)?;
    let Some(agent) = agents(s, id, &vms)?.pop() else { return fail(404, "Agent nicht gefunden") };
    let sql =
        "SELECT COALESCE(macs,'[]'),COALESCE(layout,'null'),COALESCE(hardware,''),enrolled,COALESCE(replaces,'') FROM agents WHERE id=?";
    let row = |r: &rusqlite::Row| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?))
    };
    let (macs, layout, hardware, enrolled, replaces) = s.db.row(sql, [id], row)?.context("Agent nicht gefunden")?;
    let sql = "SELECT hostname,last_seen,(SELECT COUNT(*) FROM snapshots WHERE agent_id=agents.id AND deleted=0) FROM agents WHERE id=?";
    let previous = s.db.row(sql, [&replaces], |r| {
        Ok(json!({"id": replaces, "hostname": r.get::<_, String>(0)?, "last_seen": r.get::<_, i64>(1)?, "snapshots": r.get::<_, i64>(2)?}))
    })?;
    let vms = agent["vms"].clone();
    let plans = agent["plans"].clone();
    json(&json!({"agent": agent, "macs": list(&macs), "layout": serde_json::from_str::<Value>(&layout).unwrap_or_default(),
        "hardware": serde_json::from_str::<Value>(&hardware).unwrap_or_default(), "enrolled": enrolled, "replaces": previous, "clones": clones(s, id)?,
        "snapshots": crate::snapshots::query(s, "WHERE s.agent_id=? AND s.deleted=0", &[&id], 500)?, "test_scopes": crate::boottest::scopes(s, id)?,
        "jobs": jobs::query(s, "WHERE j.agent_id=?", &[&id], 30)?, "plans": plans, "vms": vms}))
}

/// Von welchem Rechner dieser kopiert wurde und welche von ihm.
fn clones(s: &Server, id: &str) -> Result<Value> {
    let mut out = json!({});
    let sql = "SELECT COALESCE(o.id,''),COALESCE(o.hostname,''),COALESCE(a.clone_seen,0),COALESCE(a.clone_info,''),COALESCE(o.hardware,'')
        FROM agents a LEFT JOIN agents o ON o.id=a.clone_of WHERE a.id=?";
    let row = |r: &rusqlite::Row| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
    };
    let (original, host, seen, info, hardware) = s.db.row(sql, [id], row)?.unwrap_or_default();
    if !original.is_empty() {
        let hw = crate::restores::hardware_line(&serde_json::from_str(&hardware).unwrap_or_default());
        out["clone_of"] = json!({"id": original, "hostname": host, "hardware": hw});
    }
    if now() - seen < 86400 {
        out["unsplit"] = json!({"seen": seen, "info": serde_json::from_str::<Value>(&info).unwrap_or_default()});
    }
    let sql = "SELECT id,hostname,enrolled,COALESCE(hardware,'') FROM agents WHERE clone_of=? AND removed=0 ORDER BY enrolled";
    let list = s.db.rows(sql, [id], |r| {
        let hw = crate::restores::hardware_line(&serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default());
        Ok(json!({"id": r.get::<_, String>(0)?, "hostname": r.get::<_, String>(1)?, "enrolled": r.get::<_, i64>(2)?, "hardware": hw}))
    })?;
    if !list.is_empty() {
        out["clones"] = json!(list);
    }
    Ok(if out == json!({}) { Value::Null } else { out })
}

pub fn patch(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct Change {
        group: Option<String>,
        machine_type: Option<String>,
    }
    let mut c: Change = r.json()?;
    if c.machine_type.as_ref().is_some_and(|t| !["", "server", "pc", "laptop", "vm"].contains(&&**t)) {
        return fail(400, "Unbekannter Maschinentyp");
    }
    c.group = c.group.map(|g| g.trim().to_owned());
    let id = r.param("id");
    let sql = "UPDATE agents SET grp=COALESCE(?,grp),machine_type=COALESCE(?,machine_type) WHERE id=?";
    if s.db.exec(sql, (&c.group, &c.machine_type, id))? == 0 {
        return fail(404, "Maschine nicht gefunden");
    }
    for (action, value) in [("agent_group", c.group), ("machine_type", c.machine_type)] {
        if let Some(v) = value {
            s.db.audit(&u.name, action, &format!("{id} → {v}"));
        }
    }
    ok()
}

pub fn delete(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.param("id");
    let mut reply = json!({"ok": "1"});
    if r.query("snapshots") == "1" {
        let host: String = s.db.get("SELECT hostname FROM agents WHERE id=?", [id])?.unwrap_or_default();
        let n = s.db.count("SELECT COUNT(*) FROM snapshots WHERE agent_id=? AND deleted=0", [id])?;
        if n > 0 && s.approval_needed() {
            crate::deletion::request(s, "agent", id, &format!("Alle {n} Backups von {host} löschen"), u).code(409)?;
            reply["requested"] = json!(true);
        } else {
            let (_, locked) = crate::deletion::drop_snapshots(&*s.db.conn()?, s.lock_clock.now(), "agent_id", id)?;
            if locked > 0 {
                reply["locked"] = json!(locked);
            }
        }
    }
    vmware::detach(s, id, &u.name)?;
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    tx.execute("DELETE FROM restore_tokens WHERE agent_id=?1 OR job_id IN (SELECT id FROM jobs WHERE agent_id=?1)", [id])?;
    tx.execute("DELETE FROM agents WHERE id=?", [id])?;
    tx.execute("DELETE FROM vms WHERE agent_id=?", [id])?;
    tx.execute("DELETE FROM plan_targets WHERE target=? OR instr(target,?)=1", (format!("agent:{id}"), format!("vm:{id}:")))?;
    let sql = "UPDATE jobs SET status='canceled',finished=? WHERE agent_id=? AND status IN ('queued','running','waiting')";
    tx.execute(sql, (now(), id))?;
    tx.commit()?;
    drop(c);
    s.db.audit(&u.name, "agent_delete", id);
    json(&reply)
}

/// Mehrere Windows mit derselben SID. Seit den Updates vom Herbst 2025 lehnen
/// sie Anmeldungen untereinander ab. Das gilt, bis eines von ihnen entfernt ist.
fn same_sids(s: &Server) -> Result<Vec<Value>> {
    let sql = "SELECT sid,id,hostname,COALESCE(hardware,'') FROM agents
        WHERE sid<>'' AND removed=0 AND imported=0 ORDER BY sid,enrolled";
    let all = s.db.rows(sql, [], |r| {
        let hw = crate::restores::hardware_line(&serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default());
        Ok((r.get::<_, String>(0)?, json!({"id": r.get::<_, String>(1)?, "hostname": r.get::<_, String>(2)?, "hardware": hw})))
    })?;
    let groups = all.chunk_by(|a, b| a.0 == b.0).filter(|g| g.len() > 1);
    Ok(groups
        .map(|g| json!({"kind": "sid", "id": g[0].1["id"], "hostname": g[0].1["hostname"], "sid": g[0].0, "systems": g.iter().map(|x| &x.1).collect::<Vec<_>>()}))
        .collect())
}

/// Systeme, die einen Blick brauchen: neu installiert, als Kopie erkannt, mit
/// der Kennung oder SID eines anderen unterwegs oder mit unbestätigtem Zertifikat.
pub fn notices(s: &App, _: &Req, _: &User) -> Reply {
    let sql = "SELECT a.id,a.hostname,p.id,p.hostname,p.last_seen,(SELECT COUNT(*) FROM snapshots WHERE agent_id=p.id AND deleted=0)
        FROM agents a JOIN agents p ON p.id=a.replaces WHERE a.removed=0 ORDER BY a.hostname";
    let mut out = s.db.rows(sql, [], |r| {
        let other = json!({"id": r.get::<_, String>(2)?, "hostname": r.get::<_, String>(3)?, "last_seen": r.get::<_, i64>(4)?, "snapshots": r.get::<_, i64>(5)?});
        Ok(json!({"kind": "replaces", "id": r.get::<_, String>(0)?, "hostname": r.get::<_, String>(1)?, "other": other}))
    })?;
    let sql = "SELECT a.id,a.hostname,a.enrolled,COALESCE(a.hardware,''),o.id,o.hostname
        FROM agents a JOIN agents o ON o.id=a.clone_of WHERE a.removed=0 AND a.enrolled>? ORDER BY a.enrolled DESC";
    out.extend(s.db.rows(sql, [now() - 7 * 86400], |r| {
        let hw = crate::restores::hardware_line(&serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default());
        Ok(json!({"kind": "clone", "id": r.get::<_, String>(0)?, "hostname": r.get::<_, String>(1)?, "time": r.get::<_, i64>(2)?, "hardware": hw,
            "other": {"id": r.get::<_, String>(4)?, "hostname": r.get::<_, String>(5)?}}))
    })?);
    let same = same_sids(s)?;
    out.retain(|n| n["kind"] != "clone" || !same.iter().any(|x| items(x, "systems").any(|y| y["id"] == n["id"])));
    out.extend(same);
    let sql = "SELECT id,hostname,clone_seen,COALESCE(clone_info,'') FROM agents WHERE removed=0 AND clone_seen>? ORDER BY hostname";
    out.extend(s.db.rows(sql, [now() - 86400], |r| {
        let info: Value = serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
        Ok(json!({"kind": "unsplit", "id": r.get::<_, String>(0)?, "hostname": r.get::<_, String>(1)?, "time": r.get::<_, i64>(2)?, "ips": info["ips"]}))
    })?);
    let sql = "SELECT id,hostname,COALESCE(json_extract(remote,'$.host'),''),json_extract(remote,'$.unconfirmed') FROM agents
        WHERE removed=0 AND proxy<>'' AND COALESCE(json_extract(remote,'$.unconfirmed'),'')<>'' ORDER BY hostname";
    out.extend(s.db.rows(sql, [], |r| {
        Ok(json!({"kind": "vmware_cert", "id": r.get::<_, String>(0)?, "hostname": r.get::<_, String>(1)?, "address": r.get::<_, String>(2)?,
            "thumbprint": r.get::<_, String>(3)?}))
    })?);
    json(&out)
}

/// Übernimmt die Geschichte des Rechners, den ein neu installierter ersetzt:
/// Sicherungen, Aufträge, Pläne und Gruppe. Der alte Eintrag verschwindet.
pub fn merge(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.param("id");
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    let old: Option<String> = tx.query_row("SELECT replaces FROM agents WHERE id=?", [id], |r| r.get(0)).optional()?;
    let Some(old) = old.filter(|o| !o.is_empty()) else { return fail(404, "kein Vorgänger zum Übernehmen") };
    let sql = "SELECT COUNT(*) FROM jobs WHERE agent_id IN (?,?) AND status IN ('running','waiting')";
    if tx.query_row(sql, [id, &old], |r| r.get::<_, i64>(0))? > 0 {
        return fail(409, "Erst nach Ende der laufenden Aufträge möglich");
    }
    for sql in [
        "UPDATE snapshots SET agent_id=?1 WHERE agent_id=?2",
        "UPDATE jobs SET agent_id=?1 WHERE agent_id=?2",
        "UPDATE restore_tokens SET agent_id=?1 WHERE agent_id=?2",
        // Was der neue Agent an VMs schon gemeldet hat, gilt
        "UPDATE OR IGNORE vms SET agent_id=?1 WHERE agent_id=?2",
        "DELETE FROM vms WHERE ?1<>?2 AND agent_id=?2",
        "INSERT OR IGNORE INTO plan_targets(plan_id,target) SELECT plan_id,'agent:'||?1 FROM plan_targets WHERE target='agent:'||?2",
        "INSERT OR IGNORE INTO plan_targets(plan_id,target)
         SELECT plan_id,'vm:'||?1||substr(target,length('vm:'||?2)+1) FROM plan_targets WHERE instr(target,'vm:'||?2||':')=1",
        "DELETE FROM plan_targets WHERE ?1<>?2 AND (target='agent:'||?2 OR instr(target,'vm:'||?2||':')=1)",
        "UPDATE agents SET grp=CASE WHEN COALESCE(grp,'')='' THEN (SELECT grp FROM agents WHERE id=?2) ELSE grp END,
         machine_type=CASE WHEN machine_type='' THEN COALESCE((SELECT machine_type FROM agents WHERE id=?2),'') ELSE machine_type END,
         replaces='' WHERE id=?1",
        "UPDATE agents SET replaces=?1 WHERE replaces=?2",
        "DELETE FROM agents WHERE ?1<>?2 AND id=?2",
    ] {
        tx.execute(sql, [id, &old])?;
    }
    tx.commit()?;
    drop(c);
    s.db.audit(&u.name, "agent_merge", &format!("{old} → {id}"));
    ok()
}

pub fn backup(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Now {
        plan_id: i64,
        /// nur diese VMs, einmalig und ohne Plan
        #[serde(deserialize_with = "nullable")]
        vms: Vec<String>,
        guest_plan: bool,
        note: String,
        #[serde(deserialize_with = "nullable")]
        skip_volumes: Vec<String>,
    }
    let q: Now = if r.body.is_empty() { Now::default() } else { r.json()? };
    if q.guest_plan && q.plan_id <= 0 {
        return fail(400, "Backup-Plan fehlt");
    }
    let id = r.param("id");
    let sql = "SELECT COALESCE(os,''),COALESCE(grp,''),removed=0 FROM agents WHERE id=?";
    let row = s.db.row(sql, [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)))?;
    let Some((os, group, present)) = row else { return fail(409, "Maschine nicht gefunden") };
    let mut b = BackupParams { plan_id: q.plan_id, kind: "image".into(), use_snapshot: true, ..BackupParams::default() };
    let mut what = format!("Plan {}", q.plan_id);
    if !q.vms.is_empty() {
        what = format!("VMs {}", q.vms.join(", "));
        b = BackupParams { kind: VM.into(), paths: q.vms, ..BackupParams::default() };
    } else if q.plan_id > 0 {
        let Some(p) = s.plan(q.plan_id)? else { return fail(404, "Plan nicht gefunden") };
        let guests = q.guest_plan && p.kind != VM;
        b.kind = if q.guest_plan { VM.into() } else { p.kind.clone() };
        let x = p.selection();
        if !present || !(if guests { x.has_guests(id) } else { x.includes(id, &group) }) {
            return fail(400, "Maschine gehört nicht zu diesem Plan");
        }
    } else {
        b.skip_volumes = q.skip_volumes.iter().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).collect();
    }
    if os == "vmware" && b.kind != VM {
        return fail(400, "Von einem VMware-Host lassen sich nur VMs sichern (Plan mit Backup-Art „VMs“)");
    }
    b.note = check_note(&q.note).code(400)?;
    let job = s.enqueue(id, b.plan_id, BACKUP, &json!(b), &u.name).code(409)?;
    s.db.audit(&u.name, "backup_now", &format!("{id} {what}"));
    json(&json!({"job_id": job}))
}

impl Server {
    pub fn queue_update(&self, agent: &str, by: &str) -> Result<i64> {
        let sql = "SELECT COALESCE(os,''),COALESCE(arch,''),COALESCE(version,'') FROM agents WHERE id=?";
        let row = self.db.row(sql, [agent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        let (os, arch, version) = row.context("Agent nicht gefunden")?;
        let Some(b) = self.update_for(&os, &arch, &version) else {
            if lock(&self.binaries).get(&format!("{os}-{arch}")).is_some_and(|b| !b.version.is_empty()) {
                bail!("Agent ist bereits auf Version {version}");
            }
            bail!("keine Agent-Version für {os}-{arch} auf dem Server (data/agents/{os}-{arch}/)");
        };
        self.enqueue(agent, 0, UPDATE, &b.update_params(), by)
    }
}

pub fn update(s: &App, r: &Req, u: &User) -> Reply {
    // Neue Dateien gingen sonst mit der alten Prüfsumme hinaus
    s.scan_binaries()?;
    let ids = match r.param("id") {
        "all" => {
            let sql = "SELECT id FROM agents WHERE removed=0 AND imported=0 AND proxy='' AND (?1='' OR grp=?1)";
            s.db.column::<String>(sql, [r.query("group")])?
        }
        id => vec![id.to_owned()],
    };
    let results: Vec<_> = ids.iter().map(|id| s.queue_update(id, &u.name)).collect();
    let queued = results.iter().filter(|r| r.is_ok()).count();
    if let (0, Some(Err(e))) = (queued, results.into_iter().find(Result::is_err)) {
        return Err(e).code(409);
    }
    s.db.audit(&u.name, "agent_update", &format!("{queued} Agents"));
    json(&json!({"queued": queued}))
}

pub fn uninstall(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.param("id");
    if vmware::detach(s, id, &u.name)? {
        // Auf dem Host ist nichts installiert
        s.db.exec("UPDATE agents SET removed=?,secret_hash='' WHERE id=?", (now(), id))?;
        let sql = "UPDATE jobs SET status='canceled',message='VMware-Host entfernt',finished=? WHERE agent_id=? AND status IN ('queued','waiting')";
        s.db.exec(sql, (now(), id))?;
        s.db.audit(&u.name, "vmware", &format!("VMware-Host {id} entfernt"));
        s.publish("agent", &json!({"id": id, "online": false, "removed": true}));
        return json(&json!({"job_id": 0}));
    }
    let job = s.enqueue(id, 0, UNINSTALL, &json!({}), &u.name)?;
    s.db.audit(&u.name, "agent_uninstall", id);
    json(&json!({"job_id": job}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_of_a_layout() {
        let part = |volume: &str, role: &str, mount: &str| json!({"volume": volume, "role": role, "mount": mount, "size": 1});
        let mut lvm = part("", "lvm", "");
        lvm["children"] = json!([part("/", "data", "/"), part("/srv", "data", "/srv/")]);
        let m =
            json!({"os": "linux", "disks": [{"number": 0, "system": true, "partitions": [part("/boot/efi", "esp", "/boot/efi"), lvm]}]});
        let got: Vec<_> = volumes(&m.to_string()).iter().map(|v| (v["key"].clone(), v["required"].clone())).collect();
        assert_eq!(json!(got), json!([["/boot/efi", true], ["/", true], ["/srv", false]]));
        assert!(volumes("").is_empty() && volumes("null").is_empty());
        assert_eq!((norm("windows", "f:\\*"), norm("linux", "/data/"), norm("linux", "/")), ("F:".into(), "/data".into(), "/".into()));
    }
}
