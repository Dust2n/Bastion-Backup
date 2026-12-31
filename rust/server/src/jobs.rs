//! Aufträge: einreihen, an Agents ausgeben, anzeigen.

use crate::auth::{Right, User, allowed, role_name};
use crate::db::now;
use crate::events::Sample;
use crate::http::{App, Fail, Reply, Req, fail, json, ok};
use crate::plans::{Plan, list};
use crate::schedule::RESTORE_QUEUE_HOURS;
use crate::state::{Server, hostname, human, lock};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::model::{nullable, zero};
use rusqlite::{ToSql, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::{IpAddr, UdpSocket};
use std::sync::atomic::Ordering::SeqCst;

pub const BACKUP: &str = "backup";
pub const RESTORE_FILES: &str = "restore_files";
pub const UPDATE: &str = "update";
pub const UNINSTALL: &str = "uninstall";
pub const RESTORE_VM: &str = "restore_vm";
pub const TEST_VM: &str = "test_vm";
pub const IMPORT: &str = "import_image";
pub const ACRONIS_SCAN: &str = "acronis_scan";
pub const VMWARE_ATTACH: &str = "vmware_attach";
pub const VMWARE_DETACH: &str = "vmware_detach";
/// Speicher bereinigen und ganz prüfen, beides macht der Server.
pub const CLEAN: &str = "storage_clean";
pub const SCRUB: &str = "storage_check";
/// Art einer Sicherung: die VMs eines Hosts.
pub const VM: &str = "vm";

/// So lange gilt ein Rechner nach seiner letzten Meldung als online.
pub const ONLINE: i64 = 120;

/// Vorgänge, die lange Daten übertragen. Nur dort lohnt es sich zu pausieren.
const LONG: [&str; 11] =
    [BACKUP, RESTORE_FILES, "restore_image", RESTORE_VM, TEST_VM, IMPORT, "storage_move", "export_file", "import_file", "verify", SCRUB];

pub fn is_restore(typ: &str) -> bool {
    [RESTORE_FILES, "restore_image", RESTORE_VM, TEST_VM].contains(&typ)
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct BackupParams {
    pub plan_id: i64,
    pub kind: String,
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub paths: Vec<String>,
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub excludes: Vec<String>,
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub skip_volumes: Vec<String>,
    /// Ordner des Servers selbst, siehe `own_data`.
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub exclude_paths: Vec<String>,
    /// Vorherige Sicherung, auf der diese aufbaut.
    #[serde(skip_serializing_if = "zero")]
    pub parent: String,
    #[serde(skip_serializing_if = "zero")]
    pub bandwidth_kbps: i64,
    pub use_snapshot: bool,
    /// Das Rettungssystem sichert, nicht der Agent.
    #[serde(skip_serializing_if = "zero")]
    pub rescue: bool,
    /// Nur diese VMs des Plans, sie sind gerade auf den Host umgezogen.
    #[serde(skip_serializing_if = "zero", deserialize_with = "nullable")]
    pub only: Vec<String>,
    /// Kommt an das fertige Backup.
    #[serde(skip_serializing_if = "zero")]
    pub note: String,
}

#[derive(Default)]
pub struct Retry {
    parent: i64,
    attempt: i64,
    due: i64,
    why: &'static str,
}

/// Weshalb ein Backup noch einmal läuft.
#[derive(Clone, Copy, PartialEq)]
enum Cause {
    /// Ein Benutzer will es.
    Asked,
    Disconnected,
    /// Es ist gespeichert, aber ein Dienst wie SQL Server war nicht bereit.
    Busy,
}

pub fn waiting(typ: &str) -> String {
    let mut m = "wartet, bis der Rechner online ist".to_owned();
    if is_restore(typ) && typ != "test_vm" {
        m += &format!(" (verfällt nach {RESTORE_QUEUE_HOURS} Stunden)");
    }
    m
}

/// Lag es an der Verbindung? Dann lohnt ein neuer Versuch.
pub fn connection_failure(message: &str) -> bool {
    let m = message.to_lowercase();
    [
        "connection reset",
        "connection refused",
        "connection timed out",
        "i/o timeout",
        "network is unreachable",
        "no route to host",
        "broken pipe",
        "tls handshake timeout",
        "verbindung unterbrochen",
        "verbindungsabbruch",
        "verbindung wurde getrennt",
        "verbindung zum server verloren",
        "connection aborted",
        "forcibly closed",
        "unexpected eof",
    ]
    .iter()
    .any(|p| m.contains(p))
}

impl Server {
    pub fn enqueue(&self, agent: &str, plan: i64, typ: &str, params: &Value, by: &str) -> Result<i64> {
        let _one = lock(&self.enqueue);
        self.enqueue_locked(agent, plan, typ, params, by, &Retry::default())
    }

    /// Wie `enqueue`, wenn der Aufrufer die Sperre schon hat.
    pub fn enqueue_locked(&self, agent: &str, plan: i64, typ: &str, params: &Value, by: &str, retry: &Retry) -> Result<i64> {
        if typ == BACKUP {
            let sql = "SELECT COUNT(*) FROM jobs WHERE agent_id=? AND plan_id=? AND type='backup' AND status IN ('queued','running')
                AND (plan_id=0 OR (COALESCE(NULLIF(json_extract(params,'$.kind'),''),(SELECT kind FROM plans WHERE id=jobs.plan_id),'')='vm')=?)";
            ensure!(
                self.db.count(sql, (agent, plan, params["kind"] == VM))? == 0,
                "für diesen Plan ist bereits ein Backup geplant oder aktiv"
            );
        }
        let seen: i64 = self.db.get("SELECT last_seen FROM agents WHERE id=?", [agent])?.context("Maschine nicht gefunden")?;
        let offline = now() - seen >= ONLINE;
        let msg = match retry.due {
            0 if offline => waiting(typ),
            0 => String::new(),
            _ => format!("Automatische Wiederholung {}{}", retry.attempt, retry.why),
        };
        let id = self.db.insert(
            "INSERT INTO jobs(agent_id,plan_id,type,params,status,created,created_by,message,retry_of,retry_attempt,not_before) VALUES(?,?,?,?,'queued',?,?,?,?,?,?)",
            params![agent, plan, typ, params.to_string(), now(), by, msg, retry.parent, retry.attempt, retry.due],
        )?;
        self.wake(agent);
        self.publish_job(id);
        if typ == BACKUP && offline {
            self.wake_on_lan(agent)?;
        }
        Ok(id)
    }

    fn wake_on_lan(&self, agent: &str) -> Result<()> {
        let macs: String = self.db.get("SELECT COALESCE(macs,'[]') FROM agents WHERE id=?", [agent])?.unwrap_or_default();
        for mac in list(&macs).iter().filter_map(|m| parse_mac(m)) {
            let packet = [&[0xff; 6][..], &mac.repeat(16)].concat();
            let send = || {
                let s = UdpSocket::bind("0.0.0.0:0")?;
                s.set_broadcast(true)?;
                s.send_to(&packet, "255.255.255.255:9")
            };
            if let Err(e) = send() {
                log!("Aufwecken von {agent}: {e}");
            }
        }
        Ok(())
    }

    pub fn append_log(&self, job: i64, lines: &[String]) -> Result<()> {
        if !lines.is_empty() {
            self.db.exec("UPDATE jobs SET log=substr(log || ?, -200000) WHERE id=?", (lines.join("\n") + "\n", job))?;
        }
        Ok(())
    }

    fn close_queued(&self, id: i64, status: &str, why: &str) -> Result<()> {
        self.db.exec("UPDATE jobs SET status=?,message=?,finished=? WHERE id=? AND status='queued'", (status, why, now(), id))?;
        self.publish_job(id);
        Ok(())
    }

    /// Nennt den Grund, warum ein Auftrag noch wartet.
    fn hold(&self, id: i64, why: &str) -> Result<()> {
        let sql = "UPDATE jobs SET message=? WHERE id=? AND status='queued' AND COALESCE(message,'')<>?";
        if self.db.exec(sql, (why, id, why))? > 0 {
            self.publish_job(id);
        }
        Ok(())
    }

    /// Der nächste Auftrag für einen Agent.
    pub fn dispatch(&self, agent: &str) -> Result<Option<Value>> {
        let sql = "SELECT id,type,plan_id,params,retry_of,retry_attempt FROM jobs WHERE agent_id=? AND status='queued' AND not_before<=? ORDER BY id";
        let queued = self.db.rows(sql, (agent, now()), |r| {
            let retry = Retry { parent: r.get(4)?, attempt: r.get(5)?, ..Retry::default() };
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, retry))
        })?;
        for (id, typ, plan, mut params, retry) in queued {
            // Bis der Auftrag als laufend gilt, darf keine Bereinigung beginnen
            let _one = lock(&self.enqueue);
            let mut secrets = None;
            let storage = match &*typ {
                BACKUP => {
                    if let Some(why) = self.backup_waits(plan)? {
                        self.hold(id, &why)?;
                        continue;
                    }
                    if retry.parent != 0
                        && let Err(e) = self.retry_valid(&retry, plan, agent, &params)
                    {
                        self.close_queued(id, "canceled", &format!("{e:#}"))?;
                        continue;
                    }
                    let storage = self.plan_storage(plan)?;
                    match self.prepare_backup(plan, &params, agent, storage) {
                        Ok(p) => params = p,
                        Err(e) => {
                            self.close_queued(id, "failed", &format!("{e:#}"))?;
                            continue;
                        }
                    }
                    storage
                }
                RESTORE_FILES | RESTORE_VM | TEST_VM => {
                    let p: Value = serde_json::from_str(&params)?;
                    if typ == TEST_VM
                        && let Err(e) = crate::boottest::still_possible(self, agent, &p)
                    {
                        self.close_queued(id, "failed", &format!("{e:#}"))?;
                        continue;
                    }
                    self.snapshot_storage(p["snapshot_id"].as_str().unwrap_or(""))?
                }
                IMPORT if self.cleaning.load(SeqCst) => {
                    self.hold(id, "wartet, bis die Bereinigung fertig ist")?;
                    continue;
                }
                IMPORT | ACRONIS_SCAN | VMWARE_ATTACH => {
                    let mut p = serde_json::from_str(&params)?;
                    let r = if typ == VMWARE_ATTACH {
                        crate::vmware::with_secrets(self, agent, &mut p)
                    } else {
                        crate::imports::with_secrets(self, &mut p)
                    };
                    if let Err(e) = r {
                        self.close_queued(id, "failed", &format!("{e:#}"))?;
                        continue;
                    }
                    secrets = Some(p);
                    if typ == IMPORT { self.default_storage()? } else { 0 }
                }
                _ => 0,
            };
            let sql =
                "UPDATE jobs SET status='running',started=?,updated=?,params=?,storage_id=?,message='' WHERE id=? AND status='queued'";
            if self.db.exec(sql, (now(), now(), &params, storage, id))? == 0 {
                continue;
            }
            if storage != 0 {
                self.set_agent_store(agent, storage);
            }
            self.publish_job(id);
            // Zugangsdaten stehen nur in dieser Antwort, nicht in der Datenbank
            let params = secrets.map_or_else(|| serde_json::from_str::<Value>(&params), Ok)?;
            return Ok(Some(json!({"id": id, "type": typ, "params": params})));
        }
        Ok(None)
    }

    pub fn backup_waits(&self, plan: i64) -> Result<Option<String>> {
        if lock(&self.moving).contains(&plan) {
            return Ok(Some("wartet, bis die Backups dieses Plans verschoben sind".into()));
        }
        if self.cleaning.load(SeqCst) {
            return Ok(Some("wartet, bis die Bereinigung fertig ist".into()));
        }
        let limit = Some(self.db.setting_int("max_parallel_backups", 10)).filter(|n| *n >= 1).unwrap_or(10);
        let running = self.db.count("SELECT COUNT(*) FROM jobs WHERE type='backup' AND status='running'", [])?;
        Ok((running >= limit)
            .then(|| format!("wartet: bereits {running} Backups gleichzeitig (Einstellung „Gleichzeitige Backups“: {limit})")))
    }

    /// Stellt die Angaben für eine Sicherung zusammen, mit dem Plan von jetzt.
    pub fn prepare_backup(&self, plan: i64, stored: &str, agent: &str, storage: i64) -> Result<String> {
        let store = self.store(storage).context("Speicherort nicht verfügbar")?;
        let mut b: BackupParams = serde_json::from_str(stored).context("Ungültige Backup-Parameter")?;
        if plan != 0 {
            let p = self.plan(plan)?.with_context(|| format!("Plan {plan} existiert nicht mehr"))?;
            let mut now = self.plan_params(&p, &b.kind, agent)?;
            if !b.only.is_empty() {
                now.paths.clone_from(&b.only);
            }
            b = BackupParams { note: b.note, only: b.only, ..now };
        }
        if b.kind.is_empty() {
            b.kind = "image".into();
        }
        if b.bandwidth_kbps == 0 {
            b.bandwidth_kbps = self.db.setting_int("bandwidth_kbps", 0);
        }
        if self.is_own_machine(agent)? {
            b.exclude_paths = self.own_data()?;
        }
        // Die vorherige Sicherung hilft nur am selben Speicherort und nur,
        // wenn ihr nichts fehlt.
        let sql = "SELECT id FROM snapshots WHERE agent_id=? AND plan_id=? AND kind=? AND deleted=0 AND damaged=0 AND storage_id=? ORDER BY time DESC LIMIT 1";
        b.parent = self.db.get(sql, (agent, b.plan_id, &b.kind, storage))?.unwrap_or_default();
        if b.rescue {
            b.parent.clear(); // lesen darf das Rettungssystem nichts
        }
        if let Some((free, reserve)) = space(store.dir()).filter(|(f, r)| f <= r) {
            bail!(storage_full(free, reserve));
        }
        Ok(serde_json::to_string(&b)?)
    }

    fn plan_params(&self, p: &Plan, kind: &str, agent: &str) -> Result<BackupParams> {
        let guests = kind == VM && p.kind != VM;
        let paths = if guests { self.guest_names(p, agent)? } else { p.paths.clone() };
        if p.kind == "image" && !guests {
            let group: String = self.db.get("SELECT COALESCE(grp,'') FROM agents WHERE id=?", [agent])?.unwrap_or_default();
            ensure!(p.selection().includes(agent, &group), "Host ist kein Image-Ziel dieses Plans");
        }
        Ok(BackupParams {
            plan_id: p.id,
            kind: if guests { VM.into() } else { p.kind.clone() },
            paths,
            excludes: p.excludes.clone(),
            skip_volumes: if guests { vec![] } else { p.skip_volumes.clone() },
            bandwidth_kbps: p.bandwidth_kbps,
            use_snapshot: p.use_snapshot,
            ..BackupParams::default()
        })
    }

    /// Läuft der Agent auf demselben Rechner wie der Server? Der Name allein
    /// ist nicht eindeutig, deshalb muss auch eine Adresse passen.
    fn is_own_machine(&self, agent: &str) -> Result<bool> {
        let sql = "SELECT hostname,COALESCE(ips,'[]') FROM agents WHERE id=?";
        let Some((host, ips)) = self.db.row(sql, [agent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? else {
            return Ok(false);
        };
        let ip = |s: &String| s.split('/').next()?.parse::<IpAddr>().ok().filter(|i| !i.is_loopback());
        // Eine eigene Adresse lässt sich öffnen, eine fremde nicht
        Ok(host.eq_ignore_ascii_case(&hostname()) && list(&ips).iter().filter_map(ip).any(|i| UdpSocket::bind((i, 0)).is_ok()))
    }

    /// Ordner, die eine Sicherung des Servers selbst auslässt: Die
    /// Speicherorte wüchsen sonst mit jedem Lauf in sich selbst.
    fn own_data(&self) -> Result<Vec<String>> {
        let mut out = vec![self.path(&["cache"]).to_string_lossy().into_owned()];
        out.extend(self.storages()?.iter().map(|x| x.path.to_string_lossy().into_owned()).filter(|p| !p.is_empty()));
        Ok(out)
    }

    // ---------- Wiederholen ----------

    /// Reiht eine fehlgeschlagene Sicherung neu ein. Der alte Auftrag bleibt,
    /// wie er war. `None`: keine automatische Wiederholung mehr.
    fn retry_backup(&self, id: i64, by: &str, cause: Cause) -> Result<Option<i64>> {
        let _one = lock(&self.enqueue);
        let (auto, busy) = (cause != Cause::Asked, cause == Cause::Busy);
        let sql = "SELECT j.agent_id,j.plan_id,j.params,j.retry_attempt FROM jobs j JOIN agents a ON j.agent_id=a.id
            WHERE j.id=?1 AND j.type='backup' AND j.cancel=0 AND a.removed=0 AND NOT EXISTS(SELECT 1 FROM jobs WHERE retry_of=j.id)
            AND CASE WHEN ?2 THEN j.status='success'
                ELSE j.status='failed' AND j.snapshot_id='' AND NOT EXISTS(SELECT 1 FROM snapshots WHERE job_id=j.id) END";
        let row = self.db.row(sql, (id, busy), |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)))?;
        let (agent, plan, params, attempts) = row.context("Nur fehlgeschlagene Backups ohne gespeicherten Snapshot und ohne Folgeauftrag können wiederholt werden. Prüfe auch die Maschine.")?;
        let mut b: BackupParams = serde_json::from_str(&params).context("Backup-Typ fehlt oder ist ungültig")?;
        ensure!(["image", "files", VM].contains(&&*b.kind), "Backup-Typ fehlt oder ist ungültig");
        ensure!(!b.rescue, "Dieses Backup lässt sich nur im Rettungssystem wiederholen");
        self.check_plan(plan, &agent, &b.kind, auto)?;
        let mut retry = Retry { parent: id, ..Retry::default() };
        let laptop = cause == Cause::Disconnected && self.is_laptop(&agent)?;
        if auto {
            if !laptop && attempts >= self.db.setting_int("backup_retries", 1).min(3) {
                return Ok(None);
            }
            retry.attempt = attempts + 1;
            (retry.due, retry.why) = if busy {
                (now() + 1800, ", weil ein Dienst beim Backup nicht bereit war")
            } else {
                (now() + 300 * retry.attempt.min(3), " nach Verbindungsabbruch")
            };
        }
        // Vorgänger und Ausnahmen gelten von dem Zeitpunkt, zu dem es losgeht
        (b.parent, b.exclude_paths, b.plan_id) = (String::new(), vec![], plan);
        let child = self.enqueue_locked(&agent, plan, BACKUP, &json!(b), by, &retry)?;
        self.db.audit(by, "backup_retry", &format!("{id} → {child}"));
        if laptop {
            // Zugeklappt oder unterwegs ist kein Fehler
            let sql =
                "UPDATE jobs SET status='canceled',message='Verbindung zum Laptop unterbrochen, das Backup wird nachgeholt' WHERE id=?";
            self.db.exec(sql, [id])?;
        }
        self.publish_job(id);
        Ok(Some(child))
    }

    pub fn retry_after_disconnect(&self, id: i64) {
        self.retry_alone(id, Cause::Disconnected);
    }

    pub fn retry_when_ready(&self, id: i64) {
        self.retry_alone(id, Cause::Busy);
    }

    fn retry_alone(&self, id: i64, cause: Cause) {
        if let Err(e) = self.retry_backup(id, "Automatik", cause) {
            log!("Auftrag {id}: keine automatische Wiederholung: {e:#}");
        }
    }

    /// Kurz nach einem Umzug sucht ein Backup die VM noch auf dem alten Host.
    /// Sobald der neue sie meldet, sichert er sie.
    pub fn follow_backups(&self) -> Result<()> {
        let sql = "SELECT id,agent_id,plan_id,started,json_extract(params,'$.missing') FROM jobs WHERE type='backup' AND status='failed'
            AND cancel=0 AND plan_id<>0 AND finished>? AND json_extract(params,'$.missing') IS NOT NULL";
        let jobs: Vec<(i64, String, i64, i64, String)> =
            self.db.rows(sql, [now() - 3600], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        for (id, old, plan, started, missing) in jobs {
            let mut hosts: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut left = vec![];
            for name in list(&missing) {
                match crate::machines::moved_to(self, &old, &name)? {
                    Some(host) => hosts.entry(host).or_default().push(name),
                    None => left.push(name),
                }
            }
            let mut log = vec![];
            for (host, mut names) in hosts {
                // Der Plan kann sie dort inzwischen von selbst gesichert haben
                let sql = "SELECT COUNT(*) FROM snapshots s, json_each(s.data,'$.volumes') v
                    WHERE s.agent_id=? AND s.plan_id=? AND s.deleted=0 AND s.time>=? AND json_extract(v.value,'$.key')=?";
                let mut open = vec![];
                for n in names.drain(..) {
                    if self.db.count(sql, (&host, plan, started, &n))? == 0 {
                        open.push(n);
                    }
                }
                if open.is_empty() {
                    continue;
                }
                let params = json!(BackupParams { plan_id: plan, kind: VM.into(), only: open.clone(), ..BackupParams::default() });
                let queued = self.check_plan(plan, &host, VM, true).and_then(|()| self.enqueue(&host, plan, BACKUP, &params, "Automatik"));
                let names = open.join(", ");
                match queued {
                    Ok(new) => log.push(format!("Umgezogen: {names}. Auftrag {new} sichert auf dem neuen Host")),
                    // Dort läuft gerade ein Backup. Ist es fertig, geht es hier weiter
                    Err(e) => {
                        log!("Auftrag {id}: {names} auf dem neuen Host nicht gesichert: {e:#}");
                        left.extend(open);
                    }
                }
            }
            let left = if left.is_empty() { None } else { Some(json!(left).to_string()) };
            let sql = "UPDATE jobs SET params=CASE WHEN ?1 IS NULL THEN json_remove(params,'$.missing') ELSE json_set(params,'$.missing',json(?1)) END WHERE id=?2";
            self.db.exec(sql, (left, id))?;
            if !log.is_empty() {
                self.append_log(id, &log)?;
                self.publish_job(id);
            }
        }
        Ok(())
    }

    fn check_plan(&self, plan: i64, agent: &str, kind: &str, auto: bool) -> Result<()> {
        if plan == 0 {
            return Ok(());
        }
        let p = self.plan(plan)?.context("Der Backup-Plan ist nicht mehr verfügbar")?;
        ensure!(p.enabled || !auto, "Plan deaktiviert");
        let group: String = self.db.get("SELECT COALESCE(grp,'') FROM agents WHERE id=?", [agent])?.unwrap_or_default();
        let x = p.selection();
        let guest = kind == VM && x.has_guests(agent);
        ensure!(guest || (p.kind == kind && x.includes(agent, &group)), "Typ oder Maschinenzuordnung des Plans hat sich geändert");
        Ok(())
    }

    /// Ein Agent kann Stunden später zurückkommen: Passt die Wiederholung noch?
    fn retry_valid(&self, r: &Retry, plan: i64, agent: &str, params: &str) -> Result<()> {
        let sql = "SELECT COUNT(*) FROM agents WHERE id=?1 AND removed=0
            AND (NOT EXISTS(SELECT 1 FROM snapshots WHERE job_id=?2) OR EXISTS(SELECT 1 FROM jobs WHERE id=?2 AND status='success'))";
        ensure!(self.db.count(sql, (agent, r.parent))? > 0, "Maschine nicht verfügbar oder Backup bereits gespeichert");
        ensure!(r.attempt <= self.db.setting_int("backup_retries", 1) || self.is_laptop(agent)?, "Automatische Wiederholung deaktiviert");
        let b: BackupParams = serde_json::from_str(params).context("Ungültige Backup-Parameter")?;
        self.check_plan(plan, agent, &b.kind, r.attempt > 0)
    }

    /// Meldet sich ein Agent ohne seinen Auftrag, wurde er neu gestartet. Eine
    /// Sicherung aus dem Rettungssystem gehört nicht dem Agent.
    pub fn close_forgotten(&self, agent: &str, running: i64) -> Result<()> {
        // Eine Wiederherstellung, zu der noch nichts kam, ging auf dem Weg zum
        // Agent verloren. Er bekommt sie noch einmal, aber nicht erst viel später.
        let sql = "UPDATE jobs SET status='queued',started=0,updated=0 WHERE agent_id=? AND type='restore_image' AND status='running'
            AND id<>? AND cancel=0 AND started>=? AND updated=started AND message='' RETURNING id";
        for id in self.db.column::<i64>(sql, (agent, running, now() - 600))? {
            self.publish_job(id);
        }
        let sql = "UPDATE jobs SET status=CASE WHEN cancel=1 THEN 'canceled' ELSE 'failed' END,
            message='Agent wurde während des Auftrags neu gestartet',finished=?
            WHERE agent_id=? AND status='running' AND id<>? AND type<>'restore_image' AND COALESCE(created_by,'')<>?
            AND NOT (type='backup' AND COALESCE(json_extract(params,'$.rescue'),0)) RETURNING id,type,status";
        let closed = self.db.rows(sql, (now(), agent, running, crate::machines::CLONE_UPDATER), |r| {
            Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
        for (id, typ, status) in closed {
            self.speeds.forget(id);
            if typ == BACKUP && status == "failed" {
                self.retry_after_disconnect(id);
            }
            self.publish_job(id);
        }
        Ok(())
    }
}

pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let b: Vec<u8> = s.split([':', '-']).map(|p| u8::from_str_radix(p, 16).ok()).collect::<Option<_>>()?;
    b.try_into().ok()
}

// ---------- Platz ----------

/// Freier Platz und die Reserve, die frei bleibt: 2 %, mindestens 5 GiB.
pub fn space(dir: &std::path::Path) -> Option<(i64, i64)> {
    crate::state::disk_free(dir).map(|(free, total)| (free, (total / 50).max(5 << 30)))
}

pub fn storage_full(free: i64, reserve: i64) -> String {
    format!(
        "Speicherort fast voll: noch {} frei, {} bleiben als Reserve frei. Speicherort vergrößern, alte Backups löschen oder Laufwerke im Plan abwählen",
        human(free),
        human(reserve)
    )
}

/// Reicht der Platz für eine Sicherung, die `need` Byte liest? Geschätzt wird
/// nur die erste, eine spätere fügt nur Änderungen hinzu.
pub fn space_verdict(free: i64, reserve: i64, need: i64, full: bool) -> Value {
    let room = free - reserve;
    if room <= 0 {
        return json!({"error": storage_full(free, reserve)});
    }
    if !full || need <= room {
        return json!({});
    }
    if room < need / 2 {
        return json!({"error": format!(
            "Zu wenig Platz für das erste Backup: zu sichern sind {}, am Speicherort sind nur {} nutzbar ({} frei, {} Reserve). Speicherort vergrößern oder Laufwerke im Plan abwählen",
            human(need), human(room), human(free), human(reserve))});
    }
    json!({"warning": format!(
        "Platz knapp: zu sichern sind {}, nutzbar {}. Reicht die Kompression nicht, bricht das Backup an der Reserve von {} ab",
        human(need), human(room), human(reserve))})
}

// ---------- Anzeigen ----------

#[derive(Serialize, Default)]
pub struct Row {
    #[serde(skip_serializing_if = "zero")]
    retry_of: i64,
    #[serde(skip_serializing_if = "zero")]
    retry_id: i64,
    #[serde(skip_serializing_if = "zero")]
    not_before: i64,
    #[serde(skip_serializing_if = "zero")]
    updated: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rates: Vec<Sample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restore: Option<Value>,
    #[serde(skip_serializing_if = "zero")]
    cancel: bool,
    /// Lässt sich pausieren und bremsen.
    #[serde(skip_serializing_if = "zero")]
    control: bool,
    /// Bandbreite in KiB/s.
    #[serde(skip_serializing_if = "zero")]
    kbps: i64,
    pub id: i64,
    agent_id: String,
    hostname: String,
    os: String,
    os_version: String,
    hypervisor: bool,
    plan_id: i64,
    plan_name: String,
    #[serde(rename = "type")]
    typ: String,
    title: String,
    pub status: String,
    percent: f64,
    message: String,
    files: i64,
    bytes: i64,
    total: i64,
    snapshot_id: String,
    snapshot_host: String,
    created: i64,
    started: i64,
    finished: i64,
    created_by: String,
    #[serde(skip_serializing_if = "zero")]
    speed: f64,
    #[serde(skip_serializing_if = "zero")]
    eta: i64,
    #[serde(skip_serializing_if = "zero")]
    log: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Value>,
}

/// Name des Rechners zu einem Vorgang `j` mit seinem Agent `a`.
pub const HOST: &str = "COALESCE(a.hostname,CASE WHEN j.agent_id='' THEN 'Server' ELSE 'Entferntes System' END)";
/// Kleine Sicherungen melden keinen Zwischenstand, ihre Größe steht erst im Backup.
const BYTES: &str = "CASE WHEN j.bytes=0 AND j.status='success' AND j.snapshot_id<>'' THEN COALESCE((SELECT bytes FROM snapshots WHERE id=j.snapshot_id),0) ELSE j.bytes END";
/// Rechner, dessen Backup ein Vorgang des Servers behandelt.
pub const SOURCE_HOST: &str = "CASE WHEN j.agent_id='' AND j.snapshot_id<>'' THEN COALESCE((SELECT sa.hostname FROM snapshots sn JOIN agents sa ON sa.id=sn.agent_id WHERE sn.id=j.snapshot_id),'') ELSE '' END";

pub fn query(s: &Server, filter: &str, args: &[&dyn ToSql], limit: i64) -> Result<Vec<Row>> {
    let sql = format!(
        "SELECT j.id,j.agent_id,{HOST},COALESCE(a.os,''),COALESCE(a.os_version,''),
         COALESCE(a.vm_target,'')<>'',j.plan_id,COALESCE(p.name,''),j.type,j.status,j.percent,COALESCE(j.message,''),j.files,
         {BYTES},j.total,j.snapshot_id,
         j.created,j.started,j.finished,j.created_by,j.retry_of,j.not_before,j.updated,j.cancel,
         COALESCE((SELECT id FROM jobs c WHERE c.retry_of=j.id AND c.retry_of>0),0),
         {SOURCE_HOST},
         CASE WHEN j.type='backup' THEN '' ELSE j.params END,j.control,j.paused,
         CASE WHEN j.kbps>=0 THEN j.kbps WHEN j.type='backup' AND j.status='running' THEN COALESCE(json_extract(j.params,'$.bandwidth_kbps'),0) ELSE 0 END
         FROM jobs j LEFT JOIN agents a ON a.id=j.agent_id LEFT JOIN plans p ON p.id=j.plan_id {filter} ORDER BY j.id DESC LIMIT {limit}"
    );
    let rows = s.db.rows(&sql, args, |r| {
        let j = Row {
            id: r.get(0)?,
            agent_id: r.get(1)?,
            hostname: r.get(2)?,
            os: r.get(3)?,
            os_version: r.get(4)?,
            hypervisor: r.get(5)?,
            plan_id: r.get(6)?,
            plan_name: r.get(7)?,
            typ: r.get(8)?,
            status: r.get(9)?,
            percent: r.get(10)?,
            message: r.get(11)?,
            files: r.get(12)?,
            bytes: r.get(13)?,
            total: r.get(14)?,
            snapshot_id: r.get(15)?,
            created: r.get(16)?,
            started: r.get(17)?,
            finished: r.get(18)?,
            created_by: r.get(19)?,
            retry_of: r.get(20)?,
            not_before: r.get(21)?,
            updated: r.get(22)?,
            cancel: r.get(23)?,
            retry_id: r.get(24)?,
            snapshot_host: r.get(25)?,
            control: r.get(27)?,
            kbps: r.get(29)?,
            ..Row::default()
        };
        Ok((j, r.get::<_, String>(26)?, r.get::<_, bool>(28)?))
    })?;
    rows.into_iter()
        .map(|(mut j, params, paused)| {
            if j.status == "running" {
                (j.speed, j.eta) = s.speeds.get(j.id, j.bytes, j.total);
                if paused {
                    (j.status, j.speed, j.eta) = ("paused".into(), 0.0, 0);
                }
            }
            j.control = j.control && LONG.contains(&&*j.typ) && ["running", "paused"].contains(&&*j.status);
            j.title = title(s, &j.typ, &j.agent_id, &params)?;
            Ok(j)
        })
        .collect()
}

pub fn local(t: i64, format: &str) -> String {
    let t = jiff::Timestamp::from_second(t).unwrap_or_default();
    t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime(format).to_string()
}

fn last_part(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("")
}

fn short(name: &str) -> String {
    if name.chars().count() > 32 { name.chars().take(31).chain(['…']).collect() } else { name.to_owned() }
}

/// Sagt kurz, was ein Auftrag tut. Leer, wenn der Name der Art genügt.
pub fn title(s: &Server, typ: &str, agent: &str, params: &str) -> Result<String> {
    let Ok(p) = serde_json::from_str::<Value>(params) else { return Ok(String::new()) };
    let text = |k: &str| p[k].as_str().unwrap_or("");
    let sql = "SELECT s.agent_id,COALESCE(a.hostname,''),s.time FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id WHERE s.id=?";
    let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?));
    let (owner, host, at) = match text("snapshot_id") {
        "" => Default::default(),
        id => s.db.row(sql, [id], row)?.unwrap_or_default(),
    };
    let time = if at > 0 { local(at, " vom %d.%m. %H:%M") } else { String::new() };
    let (volume, name) = (text("volume"), text("name"));
    let what = if volume.is_empty() || text("vm") == crate::vmrestore::IMAGE_TEST { host.clone() } else { format!("VM {volume}") };
    let agent_name =
        || -> Result<String> { Ok(s.db.get("SELECT hostname FROM agents WHERE id=?", [text("agent_id")])?.unwrap_or_default()) };
    Ok(match typ {
        RESTORE_FILES => match p["paths"].as_array().map_or(&[][..], |a| a) {
            [] => format!("{volume} komplett wiederherstellen").trim().to_owned(),
            [one] => format!("{} wiederherstellen", short(last_part(one.as_str().unwrap_or("")))),
            many => format!("{} Dateien und Ordner wiederherstellen", many.len()),
        },
        RESTORE_VM | TEST_VM | "export_file" if what.is_empty() => what,
        RESTORE_VM if text("restore_mode") == "replace" => format!("{what} durch Stand{time} ersetzen"),
        RESTORE_VM if name.is_empty() || name == volume => format!("{what} wiederherstellen"),
        RESTORE_VM if volume.is_empty() => format!("{} als VM {} wiederherstellen", short(&what), short(name)),
        RESTORE_VM => format!("{} als {} wiederherstellen", short(&what), short(name)),
        "restore_image" if !volume.is_empty() => format!("{what}{time} wiederherstellen"),
        "restore_image" if owner != agent && !host.is_empty() => format!("System von {host}{time} wiederherstellen"),
        "restore_image" => format!("System{time} wiederherstellen"),
        TEST_VM => format!("Starttest {what}"),
        IMPORT if !text("archive").is_empty() => format!("Import {}", short(last_part(text("archive")))),
        ACRONIS_SCAN if !text("path").is_empty() => format!("{} durchsuchen", short(text("path"))),
        UPDATE if !text("version").is_empty() => format!("Agent-Update auf {}", text("version")),
        VMWARE_ATTACH | VMWARE_DETACH => match agent_name()? {
            n if n.is_empty() => n,
            n if p["certificate"] == true => format!("Zertifikat von VMware-Host {n} lesen"),
            n if typ == VMWARE_ATTACH => format!("VMware-Host {n} verbinden"),
            n => format!("VMware-Host {n} trennen"),
        },
        "export_file" => format!("{what}{time} exportieren"),
        "import_file" => format!("Import {}", short(name)),
        SCRUB if p["part"] == true => "Teil des Speichers prüfen".into(),
        "storage_move" => {
            let to: Option<String> = s.db.get("SELECT name FROM storages WHERE id=?", [p["to"].as_i64()])?;
            to.map(|n| format!("Backups nach {n} verschieben")).unwrap_or_default()
        }
        _ => String::new(),
    })
}

pub fn all(s: &App, r: &Req, _: &User) -> Reply {
    if r.has_query("offset") {
        return crate::lists::history(s, r);
    }
    let mut filter = "WHERE 1=1".to_owned();
    let mut args: Vec<&dyn ToSql> = vec![];
    let (agent, typ, status) = (r.query("agent"), r.query("type"), r.query("status"));
    if !agent.is_empty() {
        filter += " AND j.agent_id=?";
        args.push(&agent);
    }
    if !typ.is_empty() {
        filter += " AND j.type=?";
        args.push(&typ);
    }
    let bound = |name: &str| match r.query(name) {
        "" => Ok(None),
        v => v.parse::<i64>().map(Some).or_else(|_| fail(400, "Ungültiger Zeitraum")),
    };
    let (from, until) = (bound("from")?, bound("until")?);
    if let Some(t) = &from {
        filter += " AND j.created>=?";
        args.push(t);
    }
    if let Some(t) = &until {
        filter += " AND j.created<?";
        args.push(t);
    }
    if status == "active" {
        filter += " AND j.status IN ('queued','running','waiting')";
    } else if !status.is_empty() {
        filter += " AND j.status=?";
        args.push(&status);
    }
    let limit = r.query("limit").parse().ok().filter(|n| (1..=1000).contains(n)).unwrap_or(200);
    json(&query(s, &filter, &args, limit)?)
}

pub fn one(s: &App, r: &Req, _: &User) -> Reply {
    let id = r.id();
    let Some(mut j) = query(s, "WHERE j.id=?", &[&id], 1)?.pop() else { return fail(404, "Auftrag nicht gefunden") };
    let sql = "SELECT log,params FROM jobs WHERE id=?";
    let (log, params) = s.db.row(sql, [id], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?.unwrap_or_default();
    j.log = log;
    let mut params: Value = serde_json::from_str(&params).unwrap_or_default();
    if let Some(p) = params.as_object_mut() {
        for secret in ["token", "code", "share_password", "archive_password", "password", "secret"] {
            p.remove(secret);
        }
    }
    j.params = Some(params);
    if j.status == "running" {
        j.rates = s.speeds.samples(id);
    }
    j.restore = crate::restores::records(s, "WHERE job_id=?", &[&id], 1)?.pop();
    json(&j)
}

pub fn cancel(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.id();
    if !allowed(&u.role, Right::Operator) {
        let typ: String = s.db.get("SELECT type FROM jobs WHERE id=?", [id])?.unwrap_or_default();
        if !typ.starts_with("restore_") {
            return fail(403, format!("{} können nur Wiederherstellungen abbrechen", role_name(&u.role).unwrap_or("?")));
        }
    }
    let sql = "UPDATE jobs SET status='canceled',finished=?,message='vom Administrator abgebrochen' WHERE id=? AND status IN ('queued','waiting')";
    s.db.exec(sql, (now(), id))?;
    s.db.exec("UPDATE jobs SET cancel=1 WHERE id=? AND status='running'", [id])?;
    s.db.exec("DELETE FROM restore_tokens WHERE job_id=? AND (SELECT status FROM jobs WHERE id=?)='canceled'", [id, id])?;
    // Ein laufendes Rettungssystem erfährt mit dem Token nur noch, dass Schluss ist
    s.db.exec("UPDATE restore_tokens SET code_hash='' WHERE job_id=?", [id])?;
    s.publish_job(id);
    s.db.audit(&u.name, "job_cancel", &id.to_string());
    ok()
}

impl Server {
    /// Was der Agent zu seinem Auftrag wissen muss.
    pub fn wish(&self, id: i64, cancel: bool) -> Result<Value> {
        let row = |r: &rusqlite::Row| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?, r.get::<_, i64>(2)?));
        let (canceled, paused, kbps) =
            self.db.row("SELECT cancel,paused,kbps FROM jobs WHERE id=?", [id], row)?.unwrap_or((true, false, -1));
        let mut w = json!({"cancel": cancel && canceled, "paused": paused && !canceled});
        if kbps >= 0 {
            w["limit"] = json!(kbps);
        }
        Ok(w)
    }
}

/// Pausiert, setzt fort oder ändert die Bandbreite (KiB/s, 0: ohne Grenze).
pub fn control(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct Change {
        paused: Option<bool>,
        kbps: Option<i64>,
    }
    let (id, c): (_, Change) = (r.id(), r.json()?);
    let Some(j) = query(s, "WHERE j.id=?", &[&id], 1)?.pop() else { return fail(404, "Auftrag nicht gefunden") };
    if !j.control {
        return fail(409, "Dieser Vorgang lässt sich nicht pausieren oder bremsen. Ist der Agent aktuell?");
    }
    if let Some(p) = c.paused {
        s.db.exec("UPDATE jobs SET paused=? WHERE id=?", (p, id))?;
        s.db.audit(&u.name, if p { "job_pause" } else { "job_resume" }, &id.to_string());
    }
    if let Some(k) = c.kbps {
        if !(0..=1 << 30).contains(&k) {
            return fail(400, "Ungültige Bandbreite");
        }
        s.db.exec("UPDATE jobs SET kbps=? WHERE id=?", (k, id))?;
        s.db.audit(&u.name, "job_limit", &format!("{id}: {}/s", human(k * 1024)));
    }
    s.publish_job(id);
    ok()
}

pub fn retry(s: &App, r: &Req, u: &User) -> Reply {
    match s.retry_backup(r.id(), &u.name, Cause::Asked) {
        Ok(id) => json(&json!({"job_id": id})),
        Err(e) => Err(Fail(axum::http::StatusCode::CONFLICT, format!("{e:#}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_for_first_backup() {
        const G: i64 = 1 << 30;
        assert_eq!(space_verdict(100 * G, 5 * G, 90 * G, true), json!({}));
        assert_eq!(space_verdict(100 * G, 5 * G, 900 * G, false), json!({}));
        assert!(space_verdict(100 * G, 5 * G, 150 * G, true)["warning"].is_string());
        assert!(space_verdict(100 * G, 5 * G, 300 * G, true)["error"].is_string());
        assert!(space_verdict(5 * G, 5 * G, 1, false)["error"].is_string());
    }

    #[test]
    fn short_texts() {
        assert_eq!(last_part("C:\\Daten\\Büro\\"), "Büro");
        assert_eq!(last_part("/srv/daten"), "daten");
        assert_eq!(short(&"ä".repeat(40)).chars().count(), 32);
        assert_eq!(human(5 << 30), "5,4 GB");
        assert_eq!(parse_mac("00-1a:2B-3c-4d-5e"), Some([0, 0x1a, 0x2b, 0x3c, 0x4d, 0x5e]));
        assert_eq!(parse_mac("00:11:22"), None);
    }
}
