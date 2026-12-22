//! Protokoll der Wiederherstellungen: wer, was, von wo, wohin.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Reply, Req, json};
use crate::state::Server;
use anyhow::Result;
use rusqlite::{ToSql, params};
use serde_json::{Value, json};

/// Hersteller, Modell und Seriennummer.
pub fn hardware_line(h: &Value) -> String {
    let text = |k: &str| h[k].as_str().unwrap_or("").trim();
    let (maker, model) = (text("manufacturer"), text("model"));
    let mut s = if model.starts_with(maker) { model.to_owned() } else { format!("{maker} {model}") };
    if !text("serial").is_empty() {
        s += &format!(" (S/N {})", text("serial"));
    }
    s.trim().to_owned()
}

impl Server {
    pub fn record_restore(&self, id: i64, typ: &str, result: &Value) -> Result<()> {
        let sql = "SELECT j.created_by,COALESCE(NULLIF(j.snapshot_id,''),json_extract(j.params,'$.snapshot_id'),''),COALESCE(a.hostname,'')
            FROM jobs j LEFT JOIN agents a ON a.id=j.agent_id WHERE j.id=?";
        let Some((user, snapshot, target)) =
            self.db.row(sql, [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        else {
            return Ok(());
        };
        let mut report = result["report"].clone();
        if !report.is_object() {
            report = json!({"software": "unbekannt (Agent oder Rettungsmedium ohne Bericht)"});
        }
        let given = report.as_object_mut().and_then(|r| r.remove("source")).filter(Value::is_object);
        let (mut source, mut os, mut time, mut info) = (String::new(), String::new(), 0, given.clone().unwrap_or(json!({})));
        if let Some(snap) = self.snapshot(&snapshot)? {
            (source, os, time) = (snap.hostname.clone(), snap.os.clone(), self.snapshot_time(&snapshot)?);
            if given.is_none() {
                let sql = "SELECT COALESCE(hardware,''),COALESCE(os_version,'') FROM agents WHERE id=?";
                let (hw, version) =
                    self.db.row(sql, [&snap.agent_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.unwrap_or_default();
                // Ältere Sicherungen kennen ihre Hardware nicht: die von jetzt
                let current = snap.machine.is_none();
                let hardware = snap.machine.or_else(|| serde_json::from_str(&hw).ok());
                let environment = if snap.os_version.is_empty() { version } else { snap.os_version };
                info = json!({"name": source, "environment": environment, "hardware": hardware, "current": current && hardware.is_some()});
            }
            let environment = info["environment"].as_str().or(info["host"]["environment"].as_str());
            if let Some(e) = environment.filter(|e| !e.is_empty()) {
                os = e.to_owned();
            }
        }
        if let (Some(kind @ ("Hyper-V-VM" | "Proxmox-VM" | "VMware-VM")), Some(name)) = (info["kind"].as_str(), info["name"].as_str()) {
            source = format!("{name} ({kind} auf {source})");
        }
        let message = result["message"].as_str().unwrap_or("");
        self.db.exec(
            "INSERT OR REPLACE INTO restores(job_id,time,type,user,snapshot_id,source,source_os,snapshot_time,target_host,message,report,source_info)
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            params![id, now(), typ, user, snapshot, source, os, time, target, message, report.to_string(), info.to_string()],
        )?;
        let what = match typ {
            "restore_files" => "Dateien",
            "restore_image" => "Image",
            "restore_vm" => "VM",
            _ => typ,
        };
        let to = report["target"].as_str().filter(|t| !t.is_empty() && *t != target).map(|t| format!(" · {t}")).unwrap_or_default();
        self.db.audit(&user, "restore_done", &format!("Auftrag {id}: {what} von {source} → {target}{to}"));
        Ok(())
    }
}

pub fn records(s: &Server, filter: &str, args: &[&dyn ToSql], limit: i64) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT id,job_id,time,type,user,snapshot_id,source,source_os,snapshot_time,target_host,message,report,COALESCE(source_info,'{{}}')
         FROM restores {filter} ORDER BY time DESC, id DESC LIMIT {limit}"
    );
    let value = |t: String| serde_json::from_str::<Value>(&t).unwrap_or_default();
    Ok(s.db.rows(&sql, args, |r| {
        Ok(json!({"id": r.get::<_, i64>(0)?, "job_id": r.get::<_, i64>(1)?, "time": r.get::<_, i64>(2)?, "type": r.get::<_, String>(3)?,
            "user": r.get::<_, String>(4)?, "snapshot_id": r.get::<_, String>(5)?, "source": r.get::<_, String>(6)?,
            "source_os": r.get::<_, String>(7)?, "snapshot_time": r.get::<_, i64>(8)?, "target_host": r.get::<_, String>(9)?,
            "message": r.get::<_, String>(10)?, "report": value(r.get(11)?),
            "source_info": Some(value(r.get(12)?)).filter(|i| i["name"].is_string())}))
    })?)
}

pub fn all(s: &App, r: &Req, _: &User) -> Reply {
    let q = r.query("q").trim();
    if q.is_empty() {
        return json(&records(s, "", &[], 1000)?);
    }
    let filter = "WHERE source LIKE ?1 OR target_host LIKE ?1 OR report LIKE ?1 OR source_info LIKE ?1";
    json(&records(s, filter, &[&format!("%{q}%")], 1000)?)
}
