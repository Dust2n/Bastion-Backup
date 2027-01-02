//! Löschen von Hand ist doppelt geschützt: Eine Sperrfrist verhindert es ganz,
//! und danach muss ein zweiter Administrator zustimmen. Die Aufbewahrung
//! eines Plans braucht keine Zustimmung.

use crate::auth::{Right, User, allowed, role_name};
use crate::db::now;
use crate::http::{App, Code, Fail, Reply, Req, fail, json, ok};
use crate::jobs::local;
use crate::state::Server;
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::json;

const DATE: &str = "%d.%m.%Y, %H:%M";

impl Server {
    /// Die Freigabe durch eine zweite Person ist eingeschaltet.
    pub fn approval_on(&self) -> bool {
        self.db.setting("delete_approval", "1") != "0"
    }

    /// Sie gilt erst, wenn es eine zweite Person gibt. Im Zweifel ja.
    pub fn approval_needed(&self) -> bool {
        self.approval_on() && self.db.count("SELECT COUNT(*) FROM users WHERE role IN ('admin','super')", []).unwrap_or(2) > 1
    }

    /// Bis dahin lässt sich eine Sicherung von jetzt nicht löschen.
    pub fn lock_until(&self) -> i64 {
        self.lock_from(now())
    }

    /// `time` ist eine Uhrzeit, das Ergebnis gilt für `lock_clock`.
    pub fn lock_from(&self, time: i64) -> i64 {
        match self.db.setting_int("lock_days", 0) {
            d if d > 0 => time - self.lock_clock.ahead() + d * 86400,
            _ => 0,
        }
    }
}

/// Die einzige Stelle, die Sicherungen von Hand löscht. Liefert, wie viele
/// gelöscht wurden und wie viele noch gesperrt sind. `column` ist immer fest.
/// `now` ist der Stand von `lock_clock`.
pub fn drop_snapshots(c: &Connection, now: i64, column: &'static str, value: &str) -> rusqlite::Result<(usize, i64)> {
    let sql = format!("UPDATE snapshots SET deleted=1 WHERE deleted=0 AND locked_until<=? AND {column}=?");
    let dropped = c.execute(&sql, (now, value))?;
    let sql = format!("SELECT COUNT(*) FROM snapshots WHERE deleted=0 AND {column}=?");
    Ok((dropped, c.query_row(&sql, [value], |r| r.get(0))?))
}

fn check_lock(s: &Server, until: i64) -> Result<(), Fail> {
    if until > s.lock_clock.now() {
        let until = until + s.lock_clock.ahead();
        return fail(409, format!("Das Backup ist bis {} Uhr gegen Löschen gesperrt", local(until, DATE)));
    }
    Ok(())
}

pub fn delete_snapshot(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.param("id");
    let Some(until) = s.db.get("SELECT locked_until FROM snapshots WHERE id=? AND deleted=0", [id])? else {
        return fail(404, "Backup nicht gefunden");
    };
    check_lock(s, until)?;
    if s.approval_needed() {
        return fail(409, "Das Löschen braucht die Freigabe eines zweiten Administrators. Bitte die Löschung beantragen.");
    }
    drop_snapshots(&*s.db.conn()?, s.lock_clock.now(), "id", id)?;
    s.db.audit(&u.name, "snapshot_delete", id);
    ok()
}

pub fn request(s: &App, kind: &str, id: &str, title: &str, u: &User) -> Result<()> {
    let sql = "INSERT INTO deletion_requests(kind,ref,title,user_id,user,time) VALUES(?,?,?,?,?,?)";
    if let Err(e) = s.db.exec(sql, (kind, id, title, u.id, &u.name, s.lock_clock.now())) {
        if s.db.count("SELECT COUNT(*) FROM deletion_requests WHERE kind=? AND ref=? AND state='open'", [kind, id])? > 0 {
            bail!("Dafür wartet schon ein Antrag auf Freigabe");
        }
        return Err(e.into());
    }
    s.db.audit(&u.name, &format!("{kind}_delete_request"), title);
    let (subject, name, title) = (format!("[Bastion] Freigabe nötig: {title}"), u.name.clone(), title.to_owned());
    crate::tasks::background(s, "E-Mail zur Freigabe", move |s| {
        let where_to = "Ein anderer Administrator entscheidet unter Verwaltung → Freigaben:";
        s.mail(&subject, &format!("{name} beantragt: {title}\n\n{where_to}\n{}", s.public_url()))
    });
    Ok(())
}

pub fn create(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    #[serde(default)]
    #[derive(Default)]
    struct New {
        snapshot_id: String,
        approval_off: bool,
    }
    let q: New = r.json()?;
    if q.snapshot_id.is_empty() != q.approval_off {
        return fail(400, "ungültige Anfrage");
    }
    if !s.approval_needed() {
        return fail(409, "Dafür ist keine Freigabe durch eine zweite Person nötig");
    }
    close_gone(s)?;
    if q.approval_off {
        if !allowed(&u.role, Right::Super) {
            return fail(403, format!("keine Berechtigung (Rolle {} nötig)", role_name("super").unwrap_or("?")));
        }
        request(s, "approval_off", "", "Freigabe durch eine zweite Person abschalten", u).code(409)?;
        return ok();
    }
    let sql = format!(
        "SELECT {},s.time,s.locked_until FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id WHERE s.id=? AND s.deleted=0",
        crate::snapshots::HOST
    );
    let row = s.db.row(&sql, [&q.snapshot_id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))?;
    let Some((host, time, until)) = row else { return fail(404, "Backup nicht gefunden") };
    check_lock(s, until)?;
    let title = format!("Backup von {host} vom {} löschen", local(time, DATE));
    request(s, "snapshot", &q.snapshot_id, &title, u).code(409)?;
    ok()
}

/// Beendet Anträge, die sich durch die Aufbewahrung erledigt haben.
fn close_gone(s: &Server) -> Result<()> {
    let sql = "UPDATE deletion_requests SET state='gone',decided=? WHERE state='open' AND (
        kind='snapshot' AND NOT EXISTS(SELECT 1 FROM snapshots WHERE id=ref AND deleted=0) OR
        kind='agent' AND NOT EXISTS(SELECT 1 FROM snapshots WHERE agent_id=ref AND deleted=0))";
    s.db.exec(sql, [now()])?;
    Ok(())
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

pub fn all(s: &App, _: &Req, u: &User) -> Reply {
    close_gone(s)?;
    let ahead = s.lock_clock.ahead();
    let sql =
        "SELECT id,kind,ref,title,user_id,user,time,state,decided_by FROM deletion_requests ORDER BY state='open' DESC, id DESC LIMIT 500";
    json(&s.db.rows(sql, [], |r| {
        let (kind, user) = (r.get::<_, String>(1)?, r.get::<_, String>(5)?);
        let mut x = json!({"id": r.get::<_, i64>(0)?, "title": r.get::<_, String>(3)?, "time": r.get::<_, i64>(6)? + ahead,
            "state": r.get::<_, String>(7)?, "by": r.get::<_, String>(8)?, "own": r.get::<_, i64>(4)? == u.id || same_name(&user, &u.name)});
        if kind == "snapshot" {
            x["snapshot_id"] = json!(r.get::<_, String>(2)?);
        }
        (x["kind"], x["user"]) = (json!(kind), json!(user));
        Ok(x)
    })?)
}

pub fn approve(s: &App, r: &Req, u: &User) -> Reply {
    decide(s, r.id(), u, true)
}

pub fn reject(s: &App, r: &Req, u: &User) -> Reply {
    decide(s, r.id(), u, false)
}

/// Wer den Antrag gestellt hat, kann ihn nur zurückziehen.
fn decide(s: &Server, id: i64, u: &User, approve: bool) -> Reply {
    close_gone(s)?;
    let mut c = s.db.conn()?;
    let tx = c.transaction()?;
    // Zuerst schreiben: Eine zweite Entscheidung zur selben Zeit wartet hier
    let sql = "UPDATE deletion_requests SET state=?,decided_by=?,decided=? WHERE id=? AND state='open'";
    if tx.execute(sql, (if approve { "approved" } else { "rejected" }, &u.name, now(), id))? == 0 {
        return fail(409, "Der Antrag ist nicht mehr offen");
    }
    let (kind, target, title, by_id, by, time) =
        tx.query_row("SELECT kind,ref,title,user_id,user,time FROM deletion_requests WHERE id=?", [id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
    let own = by_id == u.id || same_name(&by, &u.name);
    let mut note = String::new();
    if approve {
        if own {
            return fail(403, "Den eigenen Antrag muss eine zweite Person freigeben");
        }
        // Sonst könnte eine Person schnell ein zweites Konto anlegen oder befördern.
        // Konten von früher haben nur `created`, und das ist eine Uhrzeit
        let fresh: Option<i64> = tx
            .query_row("SELECT 1 FROM users WHERE id=? AND source='' AND iif(admin_since>0,admin_since,created)>=?", (u.id, time), |r| {
                r.get(0)
            })
            .optional()?;
        if fresh.is_some() {
            return fail(
                403,
                "Dieses Konto ist erst seit dem Antrag Administrator und kann ihn nicht freigeben. Den Antrag zurückziehen und neu stellen",
            );
        }
        if kind == "approval_off" {
            tx.execute("INSERT INTO settings(key,value) VALUES('delete_approval','0') ON CONFLICT(key) DO UPDATE SET value='0'", [])?;
        } else {
            let (dropped, locked) = drop_snapshots(&tx, s.lock_clock.now(), if kind == "agent" { "agent_id" } else { "id" }, &target)?;
            if dropped == 0 {
                return fail(409, "Das Backup ist noch gegen Löschen gesperrt");
            }
            if locked > 0 {
                note = format!("({locked} noch gesperrte Backups bleiben)");
            }
        }
    } else if own {
        tx.execute("UPDATE deletion_requests SET state='withdrawn' WHERE id=?", [id])?;
    }
    tx.commit()?;
    drop(c);
    let what = match (approve, own) {
        (true, _) => "approved",
        (_, true) => "withdrawn",
        _ => "denied",
    };
    s.db.audit(&u.name, &format!("{kind}_delete_{what}"), format!("{title}, beantragt von {by} {note}").trim_end());
    json(&json!({"ok": "1", "note": note}))
}
