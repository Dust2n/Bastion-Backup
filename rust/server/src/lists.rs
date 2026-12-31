//! Verlauf und Protokoll seitenweise. Der Server sucht, filtert und sortiert,
//! sonst kennt die Oberfläche nur die neuesten Einträge.

use crate::http::{App, Fail, Reply, Req, fail, json};
use crate::jobs::{HOST, SOURCE_HOST, query, title};
use crate::state::Server;
use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashMap;

/// So viele Einträge gibt es höchstens auf einmal, für den Export.
const MOST: i64 = 5000;

/// Ein Eintrag der Seite: seine Nummer und die seines Vorgangs, 0 = keiner.
type Entry = (i64, i64);

/// Sucht in `source`, einer Abfrage mit den Spalten id, job, kind, status, at,
/// name und text.
fn page(s: &Server, r: &Req, source: &str, kinds: &str) -> Result<(i64, Vec<Entry>), Fail> {
    let number = |name: &str| r.query(name).parse::<i64>().ok().filter(|n| *n >= 0);
    let (offset, limit) = (number("offset").unwrap_or(0), number("limit").unwrap_or(25).clamp(1, MOST));
    let sort = r.query("sort");
    let column = match sort.trim_start_matches('-') {
        "" | "time" => "at",
        "name" => "name COLLATE NOCASE",
        "status" => "status",
        _ => return fail(400, "Danach lässt sich nicht sortieren"),
    };
    let direction = if sort.is_empty() || sort.starts_with('-') { "DESC" } else { "ASC" };
    let q = r.query("q").trim().to_lowercase();
    let patterns = r.query(kinds);
    let known = fitting(s, source, patterns)?;
    let also = if q.is_empty() || r.query("also").is_empty() { vec![] } else { fitting(s, source, r.query("also"))? };
    let titled = if q.is_empty() { vec![] } else { titled(s, &q)? };
    let filter = "(?1='' OR kind IN (SELECT value FROM json_each(?2))) AND (?3='' OR status=?3)
        AND (?4='' OR kind IN (SELECT value FROM json_each(?5)) OR job IN (SELECT value FROM json_each(?6)) OR finds(text,?4))";
    let (known, also, titled) = (json!(known).to_string(), json!(also).to_string(), json!(titled).to_string());
    let args = params![patterns, known, r.query("status"), q, also, titled];
    let total = s.db.count(&format!("SELECT COUNT(*) FROM ({source}) WHERE {filter}"), args)?;
    let sql = format!(
        "SELECT id,job FROM ({source}) WHERE {filter} ORDER BY {column} {direction}, at DESC, id DESC LIMIT {limit} OFFSET {offset}"
    );
    Ok((total, s.db.rows(&sql, args, |r| Ok((r.get(0)?, r.get(1)?)))?))
}

/// Die vorhandenen Arten zu Mustern wie `login,job:*,!job:backup`: Eines ohne
/// Ausrufezeichen muss passen, wenn es solche gibt, und keines mit.
fn fitting(s: &Server, source: &str, patterns: &str) -> Result<Vec<String>> {
    if patterns.is_empty() {
        return Ok(vec![]);
    }
    let (not, yes): (Vec<_>, Vec<_>) = patterns.split(',').partition(|p| p.starts_with('!'));
    let not: Vec<_> = not.iter().map(|p| &p[1..]).collect();
    let sql = format!(
        "SELECT kind FROM (SELECT DISTINCT kind FROM ({source}))
         WHERE (?1='[]' OR EXISTS(SELECT 1 FROM json_each(?1) WHERE kind GLOB value))
         AND NOT EXISTS(SELECT 1 FROM json_each(?2) WHERE kind GLOB value)"
    );
    Ok(s.db.column(&sql, [json!(yes).to_string(), json!(not).to_string()])?)
}

/// Vorgänge, deren Titel den Text enthält. Er entsteht erst bei der Anzeige
/// und steht nicht in der Datenbank. Backups haben keinen eigenen.
fn titled(s: &Server, q: &str) -> Result<Vec<i64>> {
    let sql = "SELECT id,type,agent_id,params FROM jobs WHERE type<>'backup' AND status IN ('success','failed','canceled')";
    let row = |r: &rusqlite::Row| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?));
    let mut found = vec![];
    for (id, typ, agent, params) in s.db.rows(sql, [], row)? {
        if title(s, &typ, &agent, &params)?.to_lowercase().contains(q) {
            found.push(id);
        }
    }
    Ok(found)
}

/// Die Vorgänge mit diesen Nummern, bei Wiederherstellungen samt Nachweis.
fn details(s: &Server, ids: &[i64]) -> Result<HashMap<i64, Value>> {
    let ids = json!(ids).to_string();
    let mut found = HashMap::new();
    for j in query(s, "WHERE j.id IN (SELECT value FROM json_each(?))", &[&ids], -1)? {
        let j = serde_json::to_value(j)?;
        found.insert(j["id"].as_i64().unwrap_or(0), j);
    }
    for r in crate::restores::records(s, "WHERE job_id IN (SELECT value FROM json_each(?))", &[&ids], -1)? {
        // Der Nachweis bleibt auch dann, wenn der Vorgang gelöscht ist
        let id = r["job_id"].as_i64().unwrap_or(0);
        let job = found.entry(id).or_insert_with(|| {
            json!({"id": id, "hostname": r["target_host"], "type": r["type"], "status": "success", "percent": 100, "created": r["time"],
                "created_by": r["user"], "started": 0, "finished": 0, "message": r["message"], "bytes": r["report"]["bytes"]})
        });
        job["restore"] = r;
    }
    Ok(found)
}

/// Beendete Vorgänge.
pub fn history(s: &App, r: &Req) -> Reply {
    let source = format!(
        "SELECT j.id,j.id AS job,j.type AS kind,j.status,COALESCE(NULLIF(j.started,0),j.created) AS at,
         COALESCE(NULLIF({SOURCE_HOST},''),{HOST}) AS name,
         COALESCE(NULLIF({SOURCE_HOST},''),{HOST})||' '||COALESCE(p.name,'')||' '||COALESCE(r.source||' '||r.target_host||' '||
         COALESCE(json_extract(r.report,'$.hardware.manufacturer'),'')||' '||COALESCE(json_extract(r.report,'$.hardware.model'),''),'') AS text
         FROM jobs j LEFT JOIN agents a ON a.id=j.agent_id LEFT JOIN plans p ON p.id=j.plan_id LEFT JOIN restores r ON r.job_id=j.id
         WHERE j.status IN ('success','failed','canceled')
         UNION ALL SELECT job_id,job_id,type,'success',time,target_host,source||' '||target_host FROM restores WHERE job_id NOT IN (SELECT id FROM jobs)"
    );
    let (total, page) = page(s, r, &source, "type")?;
    let ids: Vec<_> = page.iter().map(|e| e.0).collect();
    let mut jobs = details(s, &ids)?;
    json(&json!({"total": total, "entries": ids.iter().filter_map(|id| jobs.remove(id)).collect::<Vec<_>>()}))
}

/// Das Protokoll der Aktionen, dazu gescheiterte Vorgänge als `job:<Art>`.
pub fn log(s: &App, r: &Req) -> Reply {
    let source = format!(
        "SELECT id,0 AS job,COALESCE(action,'') AS kind,'' AS status,time AS at,COALESCE(user,'') AS name,
         COALESCE(user,'')||' '||COALESCE(detail,'')||' '||COALESCE(action,'') AS text FROM audit
         UNION ALL SELECT j.id,j.id,'job:'||j.type,'',COALESCE(NULLIF(j.finished,0),NULLIF(j.started,0),j.created),COALESCE(NULLIF(j.created_by,''),'Server'),
         COALESCE(NULLIF(j.created_by,''),'Server')||' '||COALESCE(NULLIF({SOURCE_HOST},''),{HOST})||': '||COALESCE(j.message,'')
         FROM jobs j LEFT JOIN agents a ON a.id=j.agent_id WHERE j.status='failed'"
    );
    let (total, page) = page(s, r, &source, "action")?;
    let mut jobs = details(s, &page.iter().map(|e| e.1).filter(|id| *id > 0).collect::<Vec<_>>())?;
    let ids: Vec<_> = page.iter().filter(|e| e.1 == 0).map(|e| e.0).collect();
    let sql =
        "SELECT id,time,COALESCE(user,''),COALESCE(action,''),COALESCE(detail,'') FROM audit WHERE id IN (SELECT value FROM json_each(?))";
    let row = |r: &rusqlite::Row| {
        let (id, time) = (r.get::<_, i64>(0)?, r.get::<_, i64>(1)?);
        Ok((
            id,
            json!({"id": id, "time": time, "user": r.get::<_, String>(2)?, "action": r.get::<_, String>(3)?, "detail": r.get::<_, String>(4)?}),
        ))
    };
    let mut audit: HashMap<_, _> = s.db.rows(sql, [json!(ids).to_string()], row)?.into_iter().collect();
    let entry = |(id, job): &Entry| if *job > 0 { jobs.remove(job).map(|j| json!({"job": j})) } else { audit.remove(id) };
    json(&json!({"total": total, "entries": page.iter().filter_map(entry).collect::<Vec<_>>()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    async fn ask(s: &App, list: fn(&App, &Req) -> Reply, query: &str) -> (i64, Vec<Value>) {
        let r = list(s, &Req::asking(query)).unwrap();
        let body = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        (v["total"].as_i64().unwrap(), v["entries"].as_array().unwrap().clone())
    }

    #[tokio::test]
    async fn pages_through_everything() {
        let dir = std::env::temp_dir().join(format!("bastion-lists-{}", std::process::id()));
        let s: App = Arc::new(Server::open(&dir, 0).unwrap());
        let run = |sql: &str| s.db.conn().unwrap().execute_batch(sql).unwrap();
        run("INSERT INTO agents(id,hostname) VALUES('a','Büro'),('b','archiv');
             INSERT INTO plans(id,name) VALUES(1,'Nachts');
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1200)
               INSERT INTO jobs(id,agent_id,plan_id,type,status,created,started,finished,snapshot_id,created_by)
               SELECT i,CASE WHEN i%2 THEN 'a' ELSE 'b' END,1,'backup',CASE WHEN i%100 THEN 'success' ELSE 'failed' END,i,i,i+5,'s'||i,'Zeitplan' FROM n;
             UPDATE jobs SET message='Netz weg' WHERE status='failed';
             INSERT INTO snapshots(id,agent_id,time,bytes) VALUES('s1','a',1,77);
             INSERT INTO jobs(id,agent_id,type,status,created,started,params) VALUES
               (2001,'a','restore_files','success',2001,2001,'{\"volume\":\"/\",\"paths\":[\"/srv/Übung.txt\"]}'),
               (2002,'a','backup','running',2002,2002,'{}');
             INSERT INTO restores(job_id,time,type,user,source,target_host,report) VALUES
               (2001,2001,'restore_files','Eva','Büro','Büro','{}'),
               (1999,1999,'restore_image','Eva','alt','neu','{\"hardware\":{\"model\":\"Tower\"},\"bytes\":9}');
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<500)
               INSERT INTO audit(time,user,action,detail) SELECT i,'Eva',CASE WHEN i%50 THEN 'login' ELSE 'login_failed' END,'Gerät Ä'||i FROM n;
             INSERT INTO audit(time,user,action,detail) VALUES(9000,'admin','neues','');");

        let (total, page) = ask(&s, history, "offset=0&limit=3").await;
        assert_eq!((total, page.len()), (1202, 3), "Laufende gehören nicht in den Verlauf");
        assert_eq!((&page[0]["id"], &page[0]["restore"]["source"]), (&json!(2001), &json!("Büro")));
        // Nur der Nachweis ist noch da
        assert_eq!((&page[1]["id"], &page[1]["hostname"], &page[1]["bytes"]), (&json!(1999), &json!("neu"), &json!(9)));
        let (_, page) = ask(&s, history, "offset=1201&limit=25").await;
        assert_eq!((page.len(), &page[0]["id"], &page[0]["bytes"]), (1, &json!(1), &json!(77)), "der älteste, mit Größe aus dem Backup");
        for (query, count) in [
            ("status=failed", 12),
            ("type=restore_*", 2),
            ("type=!backup", 2),
            ("type=verify", 0),
            ("q=B%C3%9CRO", 601),
            ("q=nachts&status=failed", 12),
            ("q=tower", 0),
            ("q=neu", 1),
            // Der Titel steht nicht in der Datenbank
            ("q=%C3%BCbung", 1),
            ("q=gibtesnicht", 0),
            ("q=gibtesnicht&also=restore_files", 1),
        ] {
            assert_eq!(ask(&s, history, &format!("offset=0&{query}")).await.0, count, "{query}");
        }
        let (_, page) = ask(&s, history, "offset=0&limit=2&sort=name").await;
        assert_eq!(page.iter().map(|j| &j["id"]).collect::<Vec<_>>(), [1200, 1198], "archiv zuerst, darin das Neueste");
        assert_eq!(ask(&s, history, "offset=0&limit=99999").await.1.len(), 1202);
        assert_eq!(history(&s, &Req::asking("offset=0&sort=id;DROP")).unwrap_err().0, 400);

        let (total, page) = ask(&s, log, "offset=0&limit=2").await;
        assert_eq!((total, &page[0]["action"], &page[1]["job"]["id"]), (513, &json!("neues"), &json!(1200)));
        for (query, count) in [
            ("action=login", 490),
            ("action=*failed*,job:*", 22),
            ("action=job:*,!job:backup", 0),
            ("action=!login,!login_failed,!job:*", 1),
            ("q=ger%C3%A4t+%C3%A450", 2),
            ("q=netz+weg", 12),
            ("q=gibtesnicht&also=login_failed", 10),
            ("q=eva&action=login_failed", 10),
        ] {
            assert_eq!(ask(&s, log, &format!("offset=0&{query}")).await.0, count, "{query}");
        }
        assert_eq!(ask(&s, log, "offset=0&sort=time&limit=1").await.1[0]["time"], 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
