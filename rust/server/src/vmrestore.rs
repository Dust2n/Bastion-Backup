//! Sicherungen als neue VM oder als ganzes System zurückspielen.

use crate::auth::{ACTIVE_RESTORE, Principal, Right, User, allowed, code, sha, token};
use crate::clones::CLONE_WINDOW;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json};
use crate::jobs::{ONLINE, RESTORE_VM, TEST_VM, VM, local, waiting};
use crate::state::Server;
use anyhow::{Context, Result, bail, ensure};
use bastion_core::layout::image_disks;
use bastion_core::model::{Snapshot, zero};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Kennzeichnet den Starttest eines ganzen Rechners statt einer VM.
pub const IMAGE_TEST: &str = "@image";
const TICKET: i64 = 48 * 3600;

// ---------- Ziele ----------

/// Rechner, der VMs anlegen kann, mit dem, was er zuletzt gemeldet hat.
#[derive(Serialize)]
pub struct Target {
    #[serde(rename = "agent_id")]
    pub agent: String,
    /// ESXi-Host eines vCenters. Es nimmt den Auftrag entgegen.
    #[serde(skip_serializing_if = "zero")]
    pub node: String,
    #[serde(rename = "hostname")]
    pub host: String,
    pub online: bool,
    pub target: Value,
}

impl Target {
    pub fn can(&self, what: &str) -> bool {
        self.target[what] == true
    }

    pub fn is(&self, kind: &str) -> bool {
        self.target["kind"] == kind
    }

    /// Hyper-V legt VMs in Ordner, die anderen auf benannte Speicher.
    pub fn has_storages(&self) -> bool {
        !self.is("hyperv")
    }

    /// Kennt der Host diesen Eintrag? Netze stehen als Name da, Speicher und
    /// Clusterlaufwerke mit weiteren Angaben.
    pub fn has(&self, list: &str, name: &str) -> bool {
        let known = |x: &Value| x == name || x["name"] == name || x["id"] == name;
        !name.is_empty() && self.target[list].as_array().is_some_and(|l| l.iter().any(known))
    }

    /// So viel Arbeitsspeicher kann eine neue VM bekommen, in MiB. `None`: Der
    /// Host meldet es nicht.
    pub fn most_memory(&self) -> Option<i64> {
        self.target["memory_max"].as_i64().map(|n| n >> 20)
    }

    /// Wo das Rettungssystem in der neuen VM Netz bekommt.
    pub fn has_network(&self, name: &str) -> bool {
        self.has(if self.is("hyperv") { "switches" } else { "bridges" }, name)
    }
}

pub fn all_targets(s: &Server) -> Result<Vec<Target>> {
    let sql = "SELECT id,hostname,last_seen,vm_target FROM agents WHERE removed=0 AND vm_target<>'' ORDER BY hostname";
    let all = s.db.rows(sql, [], |r| {
        let target = serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
        Ok(Target { agent: r.get(0)?, node: String::new(), host: r.get(1)?, online: now() - r.get::<_, i64>(2)? < ONLINE, target })
    })?;
    Ok(all.into_iter().flat_map(places).collect())
}

/// Bei einem vCenter ist jeder seiner ESXi-Hosts ein Ziel.
fn places(t: Target) -> Vec<Target> {
    if t.target["kind"].as_str().is_some_and(|k| !k.is_empty()) {
        return vec![t];
    }
    let text = |n: &Value, k: &str| n[k].as_str().unwrap_or_default().to_owned();
    let one = |n: &Value| {
        // Ältere Agents nennen keine Speicher, über sie geht es noch nicht
        n["storages"].as_array()?;
        let mut target = n.clone();
        (target["kind"], target["image_vm"]) = (json!("vmware"), json!(true));
        let online = t.online && n["online"] == true && n["maintenance"] != true;
        Some(Target { agent: t.agent.clone(), node: text(n, "id"), host: text(n, "name"), online, target })
    };
    t.target["nodes"].as_array().into_iter().flatten().filter_map(one).collect()
}

pub fn targets(s: &App, _: &Req, _: &User) -> Reply {
    json(&all_targets(s)?)
}

/// Was im Dialog für die neue VM gewählt wurde.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Options {
    #[serde(skip_serializing_if = "zero")]
    pub cluster: String,
    #[serde(skip_serializing_if = "zero")]
    pub csv: String,
    /// Netz, über das das Rettungssystem den Server erreicht.
    #[serde(skip_serializing_if = "zero")]
    pub recovery_switch: String,
    /// 0: ohne VLAN
    #[serde(skip_serializing_if = "zero")]
    pub recovery_vlan: i64,
    #[serde(skip_serializing_if = "zero")]
    pub cpus: i64,
    #[serde(skip_serializing_if = "zero")]
    pub memory_mib: i64,
    pub name: String,
    /// Leer: ohne Verbindung, damit die Kopie das Original nicht stört.
    #[serde(skip_serializing_if = "zero")]
    pub network: String,
    #[serde(skip_serializing_if = "zero")]
    pub path: String,
    #[serde(skip_serializing_if = "zero")]
    pub storage: String,
    /// ESXi-Host, wenn ein vCenter das Ziel ist.
    #[serde(skip_serializing_if = "zero")]
    pub node: String,
    #[serde(skip_serializing_if = "zero")]
    pub vmid: i64,
    #[serde(skip_serializing_if = "zero")]
    pub os_type: String,
    #[serde(skip_serializing_if = "zero")]
    pub keep_mac: bool,
    #[serde(skip_serializing_if = "zero")]
    pub start: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Order {
    pub restore_mode: String,
    pub agent_id: String,
    /// VM in der Sicherung eines Hosts, leer bei einem Systemabbild.
    pub volume: String,
    #[serde(flatten)]
    pub options: Options,
}

pub fn check_vlan(id: i64) -> Result<()> {
    ensure!((0..=4094).contains(&id), "VLAN muss zwischen 1 und 4094 liegen");
    Ok(())
}

/// Prüft Ziel und Angaben und verwirft, was dieser Host nicht braucht.
pub fn check_target(s: &Server, o: &mut Order, image: bool) -> Result<Target> {
    let t = all_targets(s)?.into_iter().find(|t| t.agent == o.agent_id && t.node == o.options.node);
    let t = t.context("Zielrechner ist kein Hyper-V-, Proxmox- oder ESXi-Host, auf dem Bastion VMs anlegen kann")?;
    let x = &mut o.options;
    x.network = x.network.trim().to_owned();
    if !x.cluster.is_empty() || !x.csv.is_empty() {
        let fits = t.is("hyperv") && t.online && !x.cluster.is_empty() && t.target["cluster"] == *x.cluster && x.path.is_empty();
        ensure!(fits, "Aktiven Hyper-V-Clusterknoten und CSV wählen");
        ensure!(t.has("csvs", &x.csv), "CSV nicht verfügbar");
    }
    if image {
        let host = t.online && t.can("image_vm") && t.has_network(&x.recovery_switch) && o.volume.is_empty() && !x.keep_mac;
        ensure!(
            host && (1..=64).contains(&x.cpus) && (2048..=1 << 20).contains(&x.memory_mib),
            "Image-VM benötigt ein Wiederherstellungsnetz des Zielhosts, 1–64 CPUs und 2048–1048576 MB RAM"
        );
        check_vlan(x.recovery_vlan)?;
        ensure!(x.recovery_vlan == 0 || !t.is("vmware"), "Bei ESXi legt die Portgruppe das VLAN fest");
        if let Some(most) = t.most_memory() {
            ensure!(x.memory_mib <= most, "Auf {} sind höchstens {} MB Arbeitsspeicher für die VM möglich", t.host, most);
        }
    } else {
        ensure!(x.recovery_switch.is_empty() && x.recovery_vlan == 0, "Wiederherstellungsnetz nur für Images");
    }
    let network = x.network.is_empty() || t.has_network(&x.network);
    if t.has_storages() {
        ensure!(t.has("storages", &x.storage), "Bitte einen Speicher von {} für die Platten wählen", t.host);
        ensure!(network, "Netzwerk {} ist auf {} nicht bekannt", x.network, t.host);
        ensure!(x.vmid == 0 || (100..=999_999_999).contains(&x.vmid), "VM-ID muss zwischen 100 und 999999999 liegen");
        if !["windows", "linux"].contains(&&*x.os_type) {
            x.os_type.clear();
        }
        x.path.clear();
    } else {
        ensure!(network, "Virtueller Switch {} ist auf {} nicht bekannt", x.network, t.host);
        if !x.storage.is_empty() && x.cluster.is_empty() {
            ensure!(t.has("storages", &x.storage), "{} gibt es auf {} nicht als Speicher für VMs", x.storage, t.host);
            x.path = x.storage.clone();
        }
        (x.storage, x.vmid, x.os_type) = (String::new(), 0, String::new());
    }
    Ok(t)
}

/// Passt der Zweck (Test, neue Maschine, Ersatz) zum Netz des neuen Systems?
pub fn check_mode(s: &Server, snap: &Snapshot, mode: &str, network: &str, keep_mac: bool) -> Result<()> {
    let image = snap.kind == "image";
    match mode {
        // Clients, die den Zweck noch nicht kennen
        "" => {}
        "test" => ensure!(network.is_empty() && !keep_mac, "Test nur ohne Netzwerk und ohne Original-MAC"),
        "new" => {
            ensure!(!keep_mac, "Neue Maschine benötigt neue MAC-Adressen");
            // Bei einem Systemabbild, auch einem importierten, gibt das
            // Rettungssystem dem Agent darin eine eigene Kennung
            ensure!(network.is_empty() || image, "Kopie vor dem Verbinden im Gast einrichten");
        }
        // In der Sicherung eines Hosts steckt die Identität des Gastes selbst
        "replace" if image => {
            ensure!(snap.imported.is_empty(), "Import ohne übertragbare Agent-ID");
            let sql = "SELECT last_seen FROM agents WHERE id=? AND removed=0 AND imported=0 AND secret_hash<>'' AND proxy=''";
            let seen: i64 = s.db.get(sql, [&snap.agent_id])?.context("Kein aktiver Agenteneintrag für das Original")?;
            ensure!(now() - seen >= CLONE_WINDOW, "Original ausschalten und 10 Minuten ohne Agent-Kontakt abwarten");
        }
        "replace" => {}
        _ => bail!("Unbekannter Wiederherstellungsmodus"),
    }
    Ok(())
}

// ---------- Als neue VM ----------

pub fn start(s: &Server, snap: &Snapshot, mut o: Order, by: &str) -> Result<i64> {
    let image = snap.kind == "image";
    let mut from = &*snap.hostname;
    if image {
        image_disks(snap)?;
    } else {
        let v = snap.volumes.iter().find(|v| snap.kind == VM && v.fs == "hyperv" && v.key == o.volume);
        from = &v.context("Ein Systemabbild oder eine gesicherte VM ist erforderlich")?.key;
    }
    o.options.name = o.options.name.trim().to_owned();
    if o.options.name.is_empty() {
        o.options.name = format!("{from}-restore");
    }
    check_mode(s, snap, &o.restore_mode, &o.options.network, o.options.keep_mac)?;
    let t = check_target(s, &mut o, image)?;
    let x = &o.options;
    let mut params = json!(x);
    params["snapshot_id"] = json!(snap.id);
    params["volume"] = json!(o.volume);
    if !o.restore_mode.is_empty() {
        params["restore_mode"] = json!(o.restore_mode);
    }
    let job = s.enqueue(&t.agent, 0, RESTORE_VM, &params, by)?;
    let place = if x.cluster.is_empty() { t.host } else { format!("{} / {} / {}", t.host, x.cluster, x.csv) };
    let detail = format!("{} {} → {} auf {place} ({})", snap.id, o.volume, x.name, t.target["kind"].as_str().unwrap_or(""));
    s.db.audit(by, "restore_vm", &detail);
    Ok(job)
}

pub fn restore_vm(s: &App, r: &Req, u: &User) -> Reply {
    let Some(snap) = s.snapshot(r.param("id"))? else { return fail(404, "Backup nicht gefunden") };
    json(&json!({"job_id": start(s, &snap, r.fields()?, &u.name).code(400)?}))
}

// ---------- Rettungssystem in der neuen VM ----------

/// Der Host holt ein Ticket für das Rettungssystem oder fragt, wie weit es ist.
pub fn guest(s: &App, r: &Req, p: &Principal) -> Reply {
    let job = r.id();
    let sql = "SELECT type,params,cancel FROM jobs WHERE id=? AND agent_id=? AND status='running'";
    let row = s.db.row(sql, (job, &p.agent), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)))?;
    let Some((typ, params, canceled)) = row.filter(|j| [RESTORE_VM, TEST_VM].contains(&&*j.0)) else {
        return fail(403, "Kein laufender VM-Auftrag");
    };
    if r.method == axum::http::Method::GET {
        let sql = "SELECT progress,result FROM vm_guest WHERE job_id=?";
        let Some((progress, result)) = s.db.row(sql, [job], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? else {
            return fail(404, "Rettungsauftrag fehlt");
        };
        let mut state = json!({"progress": serde_json::from_str::<Value>(&progress)?});
        if result != "null" {
            state["result"] = serde_json::from_str(&result)?;
        }
        return json(&state);
    }
    let x: Value = serde_json::from_str(&params)?;
    let network = x["recovery_switch"].as_str().is_some_and(|n| !n.is_empty());
    if canceled || !network || (typ == TEST_VM && x["vm"] != IMAGE_TEST) {
        return fail(400, "Kein Image-Auftrag");
    }
    let Some(snap) = s.snapshot(x["snapshot_id"].as_str().unwrap_or(""))?.filter(|s| s.kind == "image") else {
        return fail(400, "Kein Systemabbild");
    };
    let token = token()?;
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    // Ein Ticket gibt es nur einmal
    if tx.execute("INSERT OR IGNORE INTO vm_guest(job_id) VALUES(?)", [job])? == 0 {
        return fail(409, "Rettungsticket konnte nicht ausgestellt werden");
    }
    let sql = "INSERT INTO restore_tokens(hash,job_id,snapshot_id,agent_id,expires) VALUES(?,?,?,?,?)";
    tx.execute(sql, (sha(&token), job, &snap.id, &p.agent, now() + TICKET))?;
    tx.commit()?;
    json(&json!({"image_vm": true, "server": "", "fingerprint": "", "token": token, "job_id": job, "snapshot_id": snap.id}))
}

// ---------- Ganzes System ----------

/// `live` startet den laufenden Rechner in das Rettungssystem, `media` wartet
/// auf eines von USB-Stick oder Netz, das sich mit dem Code meldet.
pub fn restore_image(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct System {
        agent_id: String,
        mode: String,
        delay_sec: i64,
        message: String,
        volume: String,
    }
    let Some(snap) = s.snapshot(r.param("id"))? else { return fail(404, "Backup nicht gefunden") };
    let mut q: System = r.fields()?;
    let media = q.mode == "media";
    if snap.kind == VM {
        if !media {
            return fail(400, "Eine VM lässt sich nur über das Rettungsmedium oder als neue VM wiederherstellen");
        }
        if !snap.volumes.iter().any(|v| v.key == q.volume && v.fs == "hyperv") {
            return fail(400, format!("VM {:?} nicht im Backup", q.volume));
        }
    } else if snap.kind != "image" || snap.layout.is_none() {
        return fail(400, "Nur Image-Backups können als ganzes System wiederhergestellt werden");
    } else {
        q.volume.clear();
    }
    if q.agent_id.is_empty() {
        q.agent_id.clone_from(&snap.agent_id);
    }
    let sql = "SELECT COALESCE(os,''),last_seen FROM agents WHERE id=?";
    let found = s.db.row(sql, [&q.agent_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let (os, seen) = found.unwrap_or_default();
    if !media && os != snap.os {
        return fail(400, format!("Der Ziel-Agent läuft unter {os}, das Backup stammt von {}", snap.os));
    }
    let message = match media {
        // Den Code zeigt nur der Dialog: Diese Nachricht liest jede Rolle
        true => "Wartet auf Rettungsmedium".into(),
        false if now() - seen >= ONLINE => waiting("restore_image"),
        false => String::new(),
    };
    let (token, code) = (token()?, code::<8>()?);
    let mut params = json!({"snapshot_id": snap.id, "token": if media { "" } else { &token }, "disk_number": -1, "delay_sec": q.delay_sec});
    for (k, v) in [("message", &q.message), ("volume", &q.volume)] {
        if !v.is_empty() {
            params[k] = json!(v);
        }
    }
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    let sql = "INSERT INTO jobs(agent_id,plan_id,type,params,status,created,created_by,message) VALUES(?,0,'restore_image',?,?,?,?,?)";
    tx.execute(sql, (&q.agent_id, params.to_string(), if media { "waiting" } else { "queued" }, now(), &u.name, message))?;
    let job = tx.last_insert_rowid();
    let sql = "INSERT INTO restore_tokens(hash,code_hash,job_id,snapshot_id,agent_id,expires) VALUES(?,?,?,?,?,?)";
    tx.execute(sql, (sha(&token), sha(&code), job, &snap.id, &q.agent_id, now() + TICKET))?;
    tx.commit()?;
    drop(c);
    s.wake(&q.agent_id);
    s.publish_job(job);
    s.db.audit(&u.name, "restore_image", format!("{} → {} ({}) {}", snap.id, q.agent_id, q.mode, q.volume).trim());
    json(&json!({"job_id": job, "code": code}))
}

/// VM aus der Sicherung eines Hosts, die ein Auftrag schreibt.
fn volume(s: &Server, job: i64) -> Result<String> {
    Ok(s.db.get("SELECT COALESCE(json_extract(params,'$.volume'),'') FROM jobs WHERE id=?", [job])?.unwrap_or_default())
}

pub fn info(s: &App, r: &Req, p: &Principal) -> Reply {
    let Some(x) = &p.restore else { return fail(403, "nur mit Wiederherstellungs-Token") };
    let Some(snap) = s.snapshot(&x.snapshot)? else { return fail(404, "Backup nicht gefunden") };
    let sql =
        "UPDATE jobs SET status='running',message='Wiederherstellungsumgebung verbunden' WHERE id=? AND status IN ('waiting','queued')";
    // Holt sich das Rettungssystem erst eine neue Fassung, fragt es zweimal
    if s.db.exec(sql, [x.job])? > 0 {
        s.append_log(x.job, &[format!("{} Wiederherstellungsumgebung verbunden von {}", local(now(), "%H:%M:%S"), r.client_ip())])?;
        s.publish_job(x.job);
    }
    json(&json!({"job_id": x.job, "token": "", "snapshot": snap, "volume": volume(s, x.job)?}))
}

pub fn by_code(s: &App, r: &Req, (): &()) -> Reply {
    #[derive(Deserialize)]
    struct Typed {
        #[serde(alias = "Code")]
        code: String,
    }
    if !s.codes.allow(&r.client_ip()) {
        return fail(429, "zu viele Versuche, bitte eine Minute warten");
    }
    let typed = r.json::<Typed>()?.code.trim().to_uppercase();
    if typed.is_empty() {
        return fail(400, "ungültige Anfrage");
    }
    let sql = format!("SELECT job_id,snapshot_id,agent_id FROM restore_tokens t WHERE code_hash=? AND expires>=? AND {ACTIVE_RESTORE}");
    let row = s.db.row(&sql, (sha(&typed), now()), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    let Some((job, snapshot, agent)) = row else { return fail(403, "Code ungültig oder abgelaufen") };
    let Some(snap) = s.snapshot(&snapshot)? else { return fail(404, "Backup nicht gefunden") };
    // Der Code gilt weiter, falls das Rettungssystem noch einmal starten muss.
    // Nur der letzte Start zählt, sein Token löst die früheren ab.
    let token = token()?;
    s.db.exec("DELETE FROM restore_tokens WHERE job_id=? AND code_hash=''", [job])?;
    let sql = "INSERT INTO restore_tokens(hash,job_id,snapshot_id,agent_id,expires) VALUES(?,?,?,?,?)";
    s.db.exec(sql, (sha(&token), job, &snapshot, agent, now() + TICKET))?;
    json(&json!({"job_id": job, "token": token, "snapshot": snap, "volume": volume(s, job)?}))
}

/// Anmeldung im Rettungssystem, um dort eine Sicherung auszuwählen.
pub fn login(s: &App, r: &Req, (): &()) -> Reply {
    let u = s.sign_in(r, "rescue_login_failed")?;
    let backup = r.json::<Value>()?["backup"] == true;
    if backup && !crate::rescuebackup::may(&u.role) {
        return fail(403, "Zum Sichern ist die Rolle Administrator oder Backup-Operator nötig");
    }
    if !backup && !allowed(&u.role, Right::Restore) {
        return fail(403, "Für eine Image-Wiederherstellung ist die Rolle Administrator oder Restore-Operator nötig");
    }
    let tok = token()?;
    s.db.exec("INSERT INTO sessions(hash,user_id,expires) VALUES(?,?,?)", (sha(&tok), u.id, now() + 2 * 3600))?;
    s.db.audit(&u.name, "rescue_login", &r.client_ip());
    json(&json!({"token": tok}))
}
