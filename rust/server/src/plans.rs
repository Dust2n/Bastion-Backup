//! Sicherungspläne und welche Maschinen dazugehören.

use crate::auth::User;
use crate::cron::Cron;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::jobs::{BACKUP, VM};
use crate::state::Server;
use anyhow::{Context, Result, bail, ensure};
use bastion_core::model::nullable;
use rusqlite::Row;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Plan {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub schedule: String,
    #[serde(deserialize_with = "nullable")]
    pub paths: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub excludes: Vec<String>,
    /// Beim Abbild ausgelassene Laufwerke.
    #[serde(deserialize_with = "nullable")]
    pub skip_volumes: Vec<String>,
    pub keep_last: i64,
    pub keep_daily: i64,
    pub keep_weekly: i64,
    pub keep_monthly: i64,
    pub bandwidth_kbps: i64,
    pub use_snapshot: bool,
    pub enabled: bool,
    pub storage_id: i64,
    /// `all`, `agent:<id>`, `group:<name>` oder `vm:<host>:<id oder *>`
    #[serde(deserialize_with = "nullable")]
    pub targets: Vec<String>,
}

/// Eine Regel für einen Rechner schließt seine VMs nicht mit ein.
pub struct Selection {
    direct: HashSet<String>,
    pub guests: HashMap<String, HashSet<String>>,
}

impl Selection {
    pub fn includes(&self, agent: &str, group: &str) -> bool {
        ["all".to_owned(), format!("agent:{agent}"), format!("group:{group}")].iter().any(|t| self.direct.contains(t))
    }

    pub fn has_guests(&self, agent: &str) -> bool {
        self.guests.contains_key(agent)
    }
}

/// `vm:<host>:<id>` zerlegt.
fn guest(target: &str) -> Option<(&str, &str)> {
    target.strip_prefix("vm:")?.split_once(':').filter(|(h, id)| !h.is_empty() && !id.is_empty())
}

pub fn list(json: &str) -> Vec<String> {
    serde_json::from_str::<Option<_>>(json).ok().flatten().unwrap_or_default()
}

impl Plan {
    pub fn selection(&self) -> Selection {
        let mut s = Selection { direct: HashSet::new(), guests: HashMap::new() };
        for t in &self.targets {
            if self.kind == "image" && t.starts_with("vm:") {
                if let Some((h, id)) = guest(t) {
                    s.guests.entry(h.to_owned()).or_default().insert(id.to_owned());
                }
            } else {
                s.direct.insert(t.clone());
            }
        }
        s
    }

    /// Sichert der Plan diese VM, auch wenn ihr Host kein Ziel ist?
    pub fn has_vm(&self, host: &str, id: &str, name: &str, group: &str) -> bool {
        let x = self.selection();
        if self.kind != VM {
            return x.guests.get(host).is_some_and(|g| g.contains(id) || g.contains("*"));
        }
        let named = self.paths.is_empty() || self.paths.iter().any(|n| n.to_lowercase() == name.to_lowercase());
        x.includes(host, group) && named
    }

    fn check(&mut self) -> Result<()> {
        self.name = self.name.trim().to_owned();
        ensure!(!self.name.is_empty(), "Name fehlt");
        ensure!(["image", "files", VM].contains(&&*self.kind), "Art muss image, files oder vm sein");
        let guests_fit = |t: &String| !t.starts_with("vm:") || (self.kind == "image" && guest(t).is_some());
        ensure!(self.targets.iter().all(guests_fit), "VMs über den Host benötigen einen Image-Plan");
        let numbers = [self.keep_last, self.keep_daily, self.keep_weekly, self.keep_monthly, self.bandwidth_kbps];
        ensure!(
            numbers.iter().all(|n| *n >= 0),
            "Aufbewahrung und Bandbreite dürfen nicht negativ sein (0 = alle behalten bzw. unbegrenzt)"
        );
        if !self.schedule.is_empty() {
            Cron::parse(&self.schedule).context("Zeitplan ungültig")?;
        }
        for l in [&mut self.paths, &mut self.excludes, &mut self.skip_volumes] {
            *l = l.iter().map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()).collect();
        }
        ensure!(self.kind != "files" || !self.paths.is_empty(), "Für Datei-Backups mindestens einen Pfad angeben");
        if self.kind == "image" {
            self.paths.clear()
        } else {
            self.skip_volumes.clear()
        }
        Ok(())
    }
}

const COLS: &str = "id,name,kind,schedule,paths,excludes,skip_volumes,keep_last,keep_daily,keep_weekly,keep_monthly,bandwidth_kbps,use_snapshot,enabled,storage_id";

fn plan(r: &Row) -> rusqlite::Result<Plan> {
    let texts = |i| Ok::<_, rusqlite::Error>(list(&r.get::<_, String>(i)?));
    Ok(Plan {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        schedule: r.get(3)?,
        paths: texts(4)?,
        excludes: texts(5)?,
        skip_volumes: texts(6)?,
        keep_last: r.get(7)?,
        keep_daily: r.get(8)?,
        keep_weekly: r.get(9)?,
        keep_monthly: r.get(10)?,
        bandwidth_kbps: r.get(11)?,
        use_snapshot: r.get(12)?,
        enabled: r.get(13)?,
        storage_id: r.get(14)?,
        targets: vec![],
    })
}

impl Server {
    pub fn plan(&self, id: i64) -> Result<Option<Plan>> {
        let Some(mut p) = self.db.row(&format!("SELECT {COLS} FROM plans WHERE id=?"), [id], plan)? else { return Ok(None) };
        p.targets = self.db.column("SELECT target FROM plan_targets WHERE plan_id=?", [id])?;
        Ok(Some(p))
    }

    pub fn plans(&self) -> Result<Vec<Plan>> {
        let mut all = self.db.rows(&format!("SELECT {COLS} FROM plans ORDER BY name"), [], plan)?;
        for (id, target) in self.db.rows("SELECT plan_id,target FROM plan_targets", [], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?)))? {
            if let Some(p) = all.iter_mut().find(|p| p.id == id) {
                p.targets.push(target);
            }
        }
        Ok(all)
    }

    /// Rechner eines Plans, und ob es dort um die VMs geht. Ein Rechner kann
    /// beides sein. Mit Zeitplan bleiben Rechner außen vor, die sich lange
    /// nicht gemeldet haben und nicht einzeln genannt sind.
    pub fn plan_runs(&self, p: &Plan, scheduled: bool) -> Result<Vec<(String, bool)>> {
        let x = p.selection();
        let days = if scheduled { self.db.setting_int("skip_offline_days", 30) } else { 0 };
        let cutoff = if days > 0 { now() - days * 86400 } else { 0 };
        let sql = "SELECT id,COALESCE(grp,''),last_seen,proxy<>'' FROM agents WHERE removed=0 AND imported=0 ORDER BY id";
        let agents =
            self.db.rows(sql, [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, bool>(3)?)))?;
        let mut out = vec![];
        // Im Cluster steht ein Host ohne VMs einfach bereit
        let idle = crate::machines::idle_hosts(self)?;
        for (id, group, seen, vmware) in agents {
            let awake = seen >= cutoff || x.direct.contains(&format!("agent:{id}"));
            // ein VMware-Host hat nur VMs
            if x.includes(&id, &group) && awake && (!vmware || p.kind == VM) && (p.kind != VM || !idle.contains(&id)) {
                out.push((id.clone(), p.kind == VM));
            }
            if x.guests.get(&id).is_some_and(|g| !(idle.contains(&id) && g.iter().all(|v| v == "*"))) {
                out.push((id, true));
            }
        }
        Ok(out)
    }

    pub fn queue_plan(&self, p: &Plan, by: &str, scheduled: bool) -> Result<usize> {
        let mut n = 0;
        for (agent, guests) in self.plan_runs(p, scheduled)? {
            let kind = if guests { VM } else { &p.kind };
            // Ein Rechner mit laufender Sicherung hält die anderen nicht auf
            n +=
                usize::from(self.enqueue(&agent, p.id, BACKUP, &json!({"plan_id": p.id, "kind": kind, "use_snapshot": false}), by).is_ok());
        }
        Ok(n)
    }

    /// Namen der ausgewählten VMs. Eine leere Liste bedeutet für den Host
    /// "alle", deshalb gibt es bei fehlenden oder doppelten Namen einen Fehler.
    pub fn guest_names(&self, p: &Plan, host: &str) -> Result<Vec<String>> {
        let x = p.selection();
        let Some(want) = x.guests.get(host) else { bail!("Keine VMs für diesen Host im Plan") };
        if want.contains("*") {
            return Ok(vec![]);
        }
        let vms =
            self.db.rows("SELECT id,name FROM vms WHERE agent_id=? AND gone=0 ORDER BY id", [host], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let names: Vec<&String> = vms.iter().filter(|(id, _): &&(String, String)| want.contains(id)).map(|v| &v.1).collect();
        ensure!(names.len() == want.len(), "Eine ausgewählte VM fehlt auf dem Host. Bitte Backup-Plan prüfen.");
        for n in &names {
            ensure!(!n.is_empty() && n.trim() == *n, "Ungültiger VM-Name \"{n}\"");
            let same = vms.iter().filter(|v| v.1.to_lowercase() == n.to_lowercase()).count();
            ensure!(same == 1, "VM-Name \"{n}\" ist auf diesem Host nicht eindeutig");
        }
        Ok(names.into_iter().cloned().collect())
    }

    pub fn plan_names(&self) -> Result<HashMap<String, Vec<String>>> {
        let mut out: HashMap<_, Vec<_>> = HashMap::new();
        for p in self.plans()? {
            for (agent, _) in self.plan_runs(&p, false)?.into_iter().filter(|r| !r.1) {
                out.entry(agent).or_default().push(p.name.clone());
            }
        }
        Ok(out)
    }

    /// Wie viele Maschinen ein Plan umfasst, davon VMs.
    fn plan_counts(&self, p: &Plan, vms: &[(String, String, String)]) -> Result<(usize, usize)> {
        let runs = self.plan_runs(p, false)?;
        let x = p.selection();
        let is_guest = |(host, id, name): &&(String, String, String)| match x.guests.get(host) {
            Some(g) => g.contains(id) || g.contains("*"),
            None => {
                p.kind == VM
                    && runs.iter().any(|r| r.0 == *host)
                    && (p.paths.is_empty() || p.paths.iter().any(|n| n.to_lowercase() == name.to_lowercase()))
            }
        };
        Ok((runs.iter().filter(|r| !r.1).count(), vms.iter().filter(is_guest).count()))
    }
}

pub fn all(s: &App, _: &Req, _: &User) -> Reply {
    json(&overview(s)?)
}

pub fn overview(s: &Server) -> Result<Value> {
    let vms = s.db.rows("SELECT agent_id,id,name FROM vms WHERE gone=0", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let t = jiff::ZonedDateTime::now();
    let mut out = vec![];
    for p in s.plans()? {
        let next = Cron::parse(&p.schedule).ok().filter(|_| p.enabled).and_then(|c| c.next(&t));
        let (agents, guests) = s.plan_counts(&p, &vms)?;
        out.push(json!({"plan": p, "agents": agents + guests, "guests": guests, "next": next.map_or(0, |n| n.timestamp().as_second())}));
    }
    Ok(json!(out))
}

pub fn save(s: &App, r: &Req, u: &User) -> Reply {
    let mut p: Plan = r.json()?;
    p.check().code(400)?;
    if p.storage_id != 0 {
        s.store(p.storage_id).context("Speicherort").code(400)?;
    }
    let values = rusqlite::params![
        p.name,
        p.kind,
        p.schedule,
        json!(p.paths).to_string(),
        json!(p.excludes).to_string(),
        json!(p.skip_volumes).to_string(),
        p.keep_last,
        p.keep_daily,
        p.keep_weekly,
        p.keep_monthly,
        p.bandwidth_kbps,
        p.use_snapshot,
        p.enabled,
        p.storage_id
    ];
    let before = if r.id() == 0 { 0 } else { s.plan_storage(r.id())? };
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    let cols = COLS.trim_start_matches("id,");
    let mut id = r.id();
    if id == 0 {
        let marks = "?,".repeat(values.len());
        tx.execute(&format!("INSERT INTO plans({cols},created) VALUES({marks}unixepoch())"), values)?;
        id = tx.last_insert_rowid();
    } else {
        // die Nummer steht nur aus Ziffern, sie kommt aus einer Zahl
        let set = cols.replace(',', "=?,");
        if tx.execute(&format!("UPDATE plans SET {set}=? WHERE id={id}"), values)? == 0 {
            return fail(404, "Plan nicht gefunden");
        }
    }
    tx.execute("DELETE FROM plan_targets WHERE plan_id=?", [id])?;
    for t in &p.targets {
        tx.execute("INSERT OR IGNORE INTO plan_targets(plan_id,target) VALUES(?,?)", (id, t))?;
    }
    tx.commit()?;
    drop(c);
    s.db.audit(&u.name, "plan_save", &format!("{id} {}", p.name));
    let mut out = json!({"id": id});
    let storage = s.plan_storage(id)?;
    if before != 0 && storage != before && r.query("move") == "1" {
        match crate::moves::start(s, id, storage, &u.name) {
            Ok(job) => out["move_job"] = json!(job),
            Err(e) => out["move_error"] = json!(format!("{e:#}")),
        }
    }
    json(&out)
}

pub fn delete(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.id();
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    tx.execute("DELETE FROM plans WHERE id=?", [id])?;
    tx.execute("DELETE FROM plan_targets WHERE plan_id=?", [id])?;
    tx.execute("UPDATE jobs SET status='canceled',finished=? WHERE plan_id=? AND status='queued'", (now(), id))?;
    tx.commit()?;
    drop(c);
    s.db.audit(&u.name, "plan_delete", &id.to_string());
    ok()
}

pub fn run(s: &App, r: &Req, u: &User) -> Reply {
    let Some(p) = s.plan(r.id())? else { return fail(404, "Plan nicht gefunden") };
    let n = s.queue_plan(&p, &u.name, false)?;
    s.db.audit(&u.name, "plan_run", &p.name);
    json(&json!({"queued": n}))
}

/// Auswahl beim Anlegen eines Plans: nur, was es gerade gibt.
pub fn machines(s: &App, _: &Req, _: &User) -> Reply {
    let sql =
        "SELECT id,hostname,COALESCE(os,''),os_version,ips,COALESCE(grp,''),machine_type,COALESCE(vm_target,'')<>'',COALESCE(layout,'')
        FROM agents WHERE removed=0 AND imported=0 ORDER BY lower(hostname)";
    let mut out = s.db.rows(sql, [], |r| {
        Ok(json!({"id": r.get::<_, String>(0)?, "hostname": r.get::<_, String>(1)?, "os": r.get::<_, String>(2)?, "os_version": r.get::<_, String>(3)?,
            "ips": list(&r.get::<_, String>(4)?), "group": r.get::<_, String>(5)?, "machine_type": r.get::<_, String>(6)?,
            "hypervisor": r.get::<_, bool>(7)?, "volumes": crate::machines::volumes(&r.get::<_, String>(8)?), "vms": []}))
    })?;
    let vm = |r: &Row| Ok(json!({"agent_id": r.get::<_, String>(0)?, "id": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?}));
    for v in s.db.rows("SELECT agent_id,id,name FROM vms WHERE gone=0 ORDER BY lower(name)", [], vm)? {
        if let Some(Value::Array(vms)) = out.iter_mut().find(|a| a["id"] == v["agent_id"]).map(|a| &mut a["vms"]) {
            vms.push(v);
        }
    }
    json(&out)
}
