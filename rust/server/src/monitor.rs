//! Kurzer Stand für Überwachungen wie Checkmk oder Nagios:
//! `GET /api/monitor` mit `Authorization: Bearer monitor:<Token>`.

use crate::auth::same;
use crate::db::now;
use crate::http::{App, Reply, Req, fail, json};
use crate::jobs::ONLINE;
use crate::machines::LAPTOPS;
use crate::state::Server;
use anyhow::Result;
use serde_json::{Value, json};

pub fn show(s: &App, r: &Req, (): &()) -> Reply {
    let want = s.db.setting("monitor_token", "");
    if want.is_empty() {
        return fail(404, "404 page not found");
    }
    let who = format!("monitor:{}", r.client_ip());
    if s.login.blocked(&who) {
        return fail(429, "zu viele Versuche");
    }
    if want.len() < 16 || !same(r.header("authorization").trim_start_matches("Bearer monitor:").as_bytes(), want.as_bytes()) {
        s.login.add(who);
        return fail(401, "Monitoring-Token falsch");
    }
    json(&status(s)?)
}

fn status(s: &Server) -> Result<Value> {
    let (t, limits) = (now(), s.limits());
    let mut problems = vec![];
    let sql = format!(
        "SELECT a.id,a.hostname,a.last_seen,
        COALESCE((SELECT MAX(time) FROM snapshots sn WHERE sn.agent_id=a.id AND sn.deleted=0 AND sn.damaged=0),0),
        COALESCE((SELECT status FROM jobs j WHERE j.agent_id=a.id AND j.type='backup' AND j.status IN ('success','failed','canceled') ORDER BY j.id DESC LIMIT 1),''),a.id IN {LAPTOPS}
        FROM agents a WHERE a.removed=0 AND a.imported=0 ORDER BY a.hostname"
    );
    let agents = s.db.rows(&sql, [], |r| {
        let (host, seen, last, result) = (r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?);
        let age = if last > 0 { t - last } else { -1 };
        let laptop = r.get::<_, bool>(5)?;
        let old = last < if laptop { limits.laptop_backup } else { limits.backup };
        if laptop && seen < limits.laptop_seen {
            problems.push(format!("{host}: seit {} Tagen nicht verbunden", (t - seen) / 86400));
        } else if last == 0 {
            problems.push(format!("{host}: kein Backup vorhanden"));
        } else if old {
            problems.push(format!("{host}: letztes Backup zu alt"));
        } else if result == "failed" {
            problems.push(format!("{host}: letztes Backup fehlgeschlagen"));
        }
        Ok(json!({"id": r.get::<_, String>(0)?, "hostname": host, "online": t - seen < ONLINE, "last_seen": seen, "last_backup": last,
            "backup_age": age, "last_status": result, "stale": old}))
    })?;
    let mut storages = vec![];
    for x in s.storages()? {
        let stats: Value = serde_json::from_str(&s.db.setting(&format!("storage_stats:{}", x.id), "{}")).unwrap_or_default();
        let mut row =
            json!({"name": x.name, "online": true, "free": 0, "total": 0, "used": stats["bytes"].as_i64().unwrap_or(0), "free_percent": 0});
        let volume = s.volume(x.id);
        if let Err(e) = &volume {
            (row["online"], row["error"]) = (json!(false), json!(format!("{e:#}")));
            problems.push(format!("Speicherort {} nicht erreichbar", x.name));
        } else if let Some((free, total)) = volume.ok().and_then(|v| v.space) {
            let percent = (free as f64 * 100.0 / total as f64) as i64;
            (row["free"], row["total"], row["free_percent"]) = (json!(free), json!(total), json!(percent));
            if percent < 10 {
                problems.push(format!("Speicherort {}: weniger als 10 % frei", x.name));
            }
        }
        storages.push(row);
    }
    problems.extend(crate::state::lock(&s.disk_problems).iter().cloned());
    let damaged = s.db.count("SELECT COUNT(*) FROM snapshots WHERE deleted=0 AND damaged=1", [])?;
    if damaged > 0 {
        problems.push(format!("{damaged} beschädigte Backups"));
    }
    let parsed = |key: &str| serde_json::from_str::<Value>(&s.db.setting(key, "null")).unwrap_or_default();
    let last = parsed("dr_status");
    let mut saved = 0;
    if s.db.setting("dr_passphrase", "").is_empty() {
        problems.push("Server-Backup nicht eingerichtet".into());
    } else if last["ok"] != true {
        problems.push("letztes Server-Backup fehlgeschlagen oder nie gelaufen".into());
    } else {
        saved = last["time"].as_i64().unwrap_or(0);
        if t - saved > 3 * 86400 {
            problems.push("Server-Backup älter als 3 Tage".into());
        }
    }
    Ok(
        json!({"version": crate::VERSION, "time": t, "ok": problems.is_empty(), "problems": problems, "agents": agents, "storages": storages,
        "failed_24h": s.db.count("SELECT COUNT(*) FROM jobs WHERE type='backup' AND status='failed' AND finished>?", [t - 86400])?,
        "running": s.db.count("SELECT COUNT(*) FROM jobs WHERE status='running'", [])?, "damaged_backups": damaged,
        "last_cleanup": parsed("repo_stats")["time"].as_i64().unwrap_or(0), "last_server_backup": saved}),
    )
}
