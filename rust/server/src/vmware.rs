//! VMware-Hosts. Auf ihnen läuft kein Agent: Der Server verbindet sich selbst
//! mit ihnen oder überlässt das einem Agent in ihrem Netz, dem Proxy. Beide
//! melden sich dafür mit einer eigenen Kennung je Host.

use crate::auth::{User, agent_id, sha, token};
use crate::db::now;
use crate::http::{App, Code, Fail, Reply, Req, fail, json};
use crate::jobs::{ONLINE, VMWARE_ATTACH, VMWARE_DETACH};
use crate::state::{Server, lock};
use anyhow::{Context, Result, ensure};
use bastion_agent::direct;
use bastion_core::model::zero;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Steht statt eines Proxys in `agents.proxy`: Der Server verbindet sich selbst.
pub const DIRECT: &str = "@server";

/// Hosts, die der Server gerade betreut: Geheimnis und das Zeichen zum Ende.
pub type Direct = HashMap<String, (String, Arc<AtomicBool>)>;

/// Steht als JSON in `agents.remote`.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Remote {
    host: String,
    user: String,
    #[serde(skip_serializing_if = "zero")]
    thumbprint: String,
    /// Zertifikat vom ersten Kontakt, das noch niemand bestätigt hat.
    #[serde(skip_serializing_if = "zero")]
    unconfirmed: String,
    #[serde(skip_serializing_if = "zero")]
    about: String,
    #[serde(skip_serializing_if = "zero")]
    attach_job: i64,
}

fn via(proxy: &str) -> String {
    if proxy == DIRECT { String::new() } else { format!(", Proxy {proxy}") }
}

fn thumbprint(s: &str) -> String {
    s.trim().to_lowercase().replace([':', ' ', '-'], "")
}

pub fn all(s: &App, _: &Req, _: &User) -> Reply {
    let sql = "SELECT a.id,a.hostname,a.remote,a.last_seen,a.proxy,COALESCE(p.hostname,'Bastion-Server'),COALESCE(p.last_seen,0),
        (SELECT COUNT(*) FROM vms WHERE agent_id=a.id),(SELECT COUNT(*) FROM snapshots WHERE agent_id=a.id AND deleted=0),
        COALESCE(j.status,''),COALESCE(j.message,'')
        FROM agents a LEFT JOIN agents p ON p.id=a.proxy LEFT JOIN jobs j ON j.id=json_extract(NULLIF(a.remote,''),'$.attach_job')
        WHERE a.proxy<>'' AND a.removed=0 ORDER BY lower(a.hostname)";
    json(&s.db.rows(sql, [], |r| {
        let (text, int) = (|i| r.get::<_, String>(i), |i| r.get::<_, i64>(i));
        let x: Remote = serde_json::from_str(&text(2)?).unwrap_or_default();
        Ok(json!({"id": text(0)?, "name": text(1)?, "host": x.host, "user": x.user, "about": x.about, "thumbprint": x.thumbprint, "unconfirmed": x.unconfirmed,
            "online": now() - int(3)? < ONLINE, "proxy": text(4)?, "proxy_host": text(5)?, "proxy_online": text(4)? == DIRECT || now() - int(6)? < ONLINE,
            "vms": int(7)?, "snapshots": int(8)?, "attach_job": x.attach_job, "attach_status": text(9)?, "attach_message": text(10)?}))
    })?)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Host {
    name: String,
    host: String,
    user: String,
    password: String,
    /// Agent, der den Host liest. Leer: der Server selbst.
    proxy: String,
    /// Das Zertifikat wurde erneuert: noch einmal bestätigen lassen.
    reset_thumbprint: bool,
}

impl Host {
    fn read(s: &Server, r: &Req, id: &str) -> Result<Self, Fail> {
        let mut q: Self = r.fields()?;
        for v in [&mut q.name, &mut q.host, &mut q.user] {
            *v = v.trim().to_owned();
        }
        if q.name.is_empty() {
            q.name.clone_from(&q.host);
        }
        if q.proxy.is_empty() {
            q.proxy = DIRECT.into();
        }
        q.check(s, id).code(400)?;
        Ok(q)
    }

    fn check(&self, s: &Server, id: &str) -> Result<()> {
        ensure!(!self.host.is_empty() && !self.host.contains([' ', '\t', '\\']), "Adresse des Hosts fehlt oder ist ungültig");
        ensure!(!self.user.is_empty(), "Benutzer fehlt");
        let sql = "SELECT proxy='' AND os IN ('windows','linux') FROM agents WHERE id=? AND removed=0 AND imported=0";
        let fits = self.proxy == DIRECT || s.db.get(sql, [&self.proxy])?.context("Agent zum Lesen (Proxy) nicht gefunden")?;
        ensure!(fits, "als Proxy eignet sich nur ein Agent auf Windows oder Linux");
        let sql = "SELECT COUNT(*) FROM agents WHERE removed=0 AND proxy<>'' AND id<>?
            AND (lower(hostname)=lower(?) OR lower(json_extract(NULLIF(remote,''),'$.host'))=lower(?))";
        ensure!(s.db.count(sql, [id, &self.name, &self.host])? == 0, "diesen VMware-Host gibt es schon");
        Ok(())
    }
}

pub fn create(s: &App, r: &Req, u: &User) -> Reply {
    let q = Host::read(s, r, "")?;
    if q.password.is_empty() {
        return fail(400, "Passwort fehlt");
    }
    let id = agent_id()?;
    let remote = json!({"host": q.host, "user": q.user}).to_string();
    // Das Geheimnis entsteht erst, wenn der Agent den Auftrag abholt
    let sql = "INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,proxy,remote,remote_secret) VALUES(?,?,'vmware','','',?,?,?,?)";
    s.db.exec(sql, (&id, &q.name, now(), &q.proxy, remote, s.seal(&q.password)?))?;
    let job = attach(s, &id, &q.proxy, &u.name)?;
    s.db.audit(&u.name, "vmware", &format!("VMware-Host {} ({}) hinzugefügt{}", q.name, q.host, via(&q.proxy)));
    s.publish("enrolled", &Value::Null);
    json(&json!({"id": id, "job_id": job}))
}

fn stored(s: &Server, id: &str) -> Result<(String, Remote, String), Fail> {
    let sql = "SELECT hostname,remote,proxy FROM agents WHERE id=? AND proxy<>'' AND removed=0";
    let row = s.db.row(sql, [id], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?)))?;
    let Some((name, remote, proxy)) = row else { return fail(404, "VMware-Host nicht gefunden") };
    Ok((name, serde_json::from_str(&remote)?, proxy))
}

pub fn update(s: &App, r: &Req, u: &User) -> Reply {
    let id = r.param("id");
    let (_, mut x, old_proxy) = stored(s, id)?;
    let q = Host::read(s, r, id)?;
    if !x.host.eq_ignore_ascii_case(&q.host) || q.reset_thumbprint {
        (x.thumbprint, x.unconfirmed) = (String::new(), String::new());
    }
    (x.host, x.user) = (q.host, q.user);
    let secret = if q.password.is_empty() { None } else { Some(s.seal(&q.password)?) };
    let sql = "UPDATE agents SET hostname=?,proxy=?,remote=?,remote_secret=COALESCE(?,remote_secret) WHERE id=?";
    s.db.exec(sql, (&q.name, &q.proxy, serde_json::to_string(&x)?, secret, id))?;
    if old_proxy != q.proxy {
        forget(s, &old_proxy, id, &u.name);
    }
    let job = attach(s, id, &q.proxy, &u.name)?;
    s.db.audit(&u.name, "vmware", &format!("VMware-Host {} ({}) geändert{}", q.name, x.host, via(&q.proxy)));
    json(&json!({"ok": true, "job_id": job}))
}

/// Bestätigt genau das Zertifikat, das der Administrator gesehen hat.
pub fn confirm(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct Seen {
        thumbprint: String,
    }
    let (id, want) = (r.param("id"), thumbprint(&r.json::<Seen>()?.thumbprint));
    let (name, mut x, proxy) = stored(s, id)?;
    if want.is_empty() || x.unconfirmed != want {
        return fail(409, "Der Host zeigt inzwischen ein anderes Zertifikat, bitte neu prüfen");
    }
    (x.thumbprint, x.unconfirmed) = (want, String::new());
    s.db.exec("UPDATE agents SET remote=? WHERE id=?", (serde_json::to_string(&x)?, id))?;
    let job = attach(s, id, &proxy, &u.name)?;
    let detail = format!("Zertifikat von VMware-Host {name} ({}) bestätigt: SHA-256 {}", x.host, x.thumbprint);
    s.db.audit(&u.name, "vmware", &detail);
    json(&json!({"ok": true, "job_id": job}))
}

/// Verbindet den Host oder übergibt ihn an den Agent, der ihn liest.
fn attach(s: &App, id: &str, proxy: &str, by: &str) -> Result<i64> {
    if proxy == DIRECT {
        let sql = "INSERT INTO jobs(agent_id,plan_id,type,params,status,created,started,updated,created_by) VALUES(?1,0,?2,?3,'running',?4,?4,?4,?5)";
        let job = s.db.insert(sql, (id, VMWARE_ATTACH, json!({"agent_id": id}).to_string(), now(), by))?;
        s.db.exec("UPDATE agents SET remote=json_set(remote,'$.attach_job',?) WHERE id=?", (job, id))?;
        s.publish_job(job);
        let (s, id) = (s.clone(), id.to_owned());
        std::thread::spawn(move || {
            let (status, text) = match connect(&s, &id, job) {
                Ok(m) => ("success", m),
                Err(e) => ("failed", format!("{e:#}")),
            };
            let sql =
                "UPDATE jobs SET status=?1,message=?2,finished=?3,percent=CASE WHEN ?1='success' THEN 100 ELSE percent END WHERE id=?4";
            if let Err(e) = s.db.exec(sql, (status, text, now(), job)) {
                log!("VMware-Host {id}: {e:#}");
            }
            s.publish_job(job);
        });
        return Ok(job);
    }
    let sql = "UPDATE jobs SET status='canceled',message='durch neueren Auftrag ersetzt',finished=? WHERE type='vmware_attach'
        AND status='queued' AND json_extract(params,'$.agent_id')=?";
    s.db.exec(sql, (now(), id))?;
    let job = s.enqueue(proxy, 0, VMWARE_ATTACH, &json!({"agent_id": id}), by)?;
    s.db.exec("UPDATE agents SET remote=json_set(remote,'$.attach_job',?) WHERE id=?", (job, id))?;
    Ok(job)
}

/// Prüft die Verbindung und betreut den Host danach.
fn connect(s: &App, id: &str, job: i64) -> Result<String> {
    let (name, conn) = access(s, id, DIRECT)?;
    let (seen, about) = direct::probe(&conn);
    let found = |about: &str| json!({"about": about, "thumbprint": seen});
    match about {
        Ok(about) => {
            attached(s, job, true, &found(&about))?;
            serve(s, id)?;
            Ok(format!("{name} ist verbunden ({about})"))
        }
        Err(e) if e.is::<direct::Unconfirmed>() => {
            attached(s, job, true, &found(""))?;
            Ok("Noch nicht verbunden: Bitte unter „Systeme“ das Zertifikat bestätigen".into())
        }
        Err(e) => Err(e),
    }
}

/// Betreut den Host ab jetzt mit den gespeicherten Angaben.
fn serve(s: &App, id: &str) -> Result<()> {
    let (name, conn) = access(s, id, DIRECT)?;
    // Eine VM auf dem Host erreicht den Server dort, wo er selbst den Host erreicht
    let host = conn.address().rsplit_once(':').map_or(conn.address(), |(h, _)| h).to_owned();
    let own = UdpSocket::bind("0.0.0.0:0").and_then(|u| u.connect((&*host, 443)).and(u.local_addr()));
    let guests = own.map_or_else(|_| s.public_url(), |a| format!("https://{}:{}", a.ip(), s.port));
    let server = direct::Server { url: s.local_url(), guests, fingerprint: s.fingerprint() };
    let mut all = lock(&s.direct);
    // Ein laufender Auftrag soll sein Ergebnis noch melden können
    let secret = match all.get(id) {
        Some((secret, stop)) => {
            stop.store(true, Relaxed);
            secret.clone()
        }
        None => token()?,
    };
    s.db.exec("UPDATE agents SET secret_hash=? WHERE id=?", (sha(&secret), id))?;
    let stop = Arc::new(AtomicBool::new(false));
    direct::serve(server, id, &secret, &name, conn, stop.clone(), move |t| log!("{t}"))?;
    all.insert(id.into(), (secret, stop));
    Ok(())
}

/// Betreut nach dem Start alle Hosts, deren Zertifikat bestätigt ist.
pub fn start(s: &App) -> Result<()> {
    let sql = "SELECT id FROM agents WHERE proxy=? AND removed=0 AND COALESCE(json_extract(NULLIF(remote,''),'$.thumbprint'),'')<>''";
    for id in s.db.column::<String>(sql, [DIRECT])? {
        serve(s, &id).unwrap_or_else(|e| log!("VMware-Host {id}: {e:#}"));
    }
    Ok(())
}

fn forget(s: &Server, proxy: &str, id: &str, by: &str) {
    if proxy == DIRECT {
        if let Some((_, stop)) = lock(&s.direct).remove(id) {
            stop.store(true, Relaxed);
        }
        return;
    }
    // Gibt es den Agent nicht mehr, muss er auch nichts vergessen
    if let Err(e) = s.enqueue(proxy, 0, VMWARE_DETACH, &json!({"agent_id": id}), by) {
        log!("VMware-Host {id}: {e:#}");
    }
}

/// Der Host wird entfernt: Sein Agent soll ihn vergessen. `false`: Es ist
/// kein VMware-Host.
pub fn detach(s: &Server, id: &str, by: &str) -> Result<bool> {
    let proxy: Option<String> = s.db.get("SELECT proxy FROM agents WHERE id=? AND proxy<>''", [id])?;
    if let Some(p) = &proxy {
        forget(s, p, id, by);
    }
    Ok(proxy.is_some())
}

/// Name und Zugang eines Hosts. Ohne bestätigtes Zertifikat fehlt das
/// Passwort: Erst sieht jemand nach, mit wem der Server spricht.
fn access(s: &Server, id: &str, proxy: &str) -> Result<(String, direct::Conn)> {
    let sql = "SELECT hostname,remote,remote_secret FROM agents WHERE id=? AND proxy=? AND removed=0";
    let row = s.db.row(sql, [id, proxy], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<Vec<u8>>>(2)?)))?;
    let (name, remote, sealed) = row.context("VMware-Host gibt es nicht mehr oder er gehört zu einem anderen Proxy")?;
    let password = s.unseal(&sealed.unwrap_or_default()).ok().context("gespeichertes Passwort nicht lesbar: bitte neu eingeben")?;
    let x: Remote = serde_json::from_str(&remote)?;
    let mut c = direct::Conn { host: x.host, ..direct::Conn::default() };
    if !x.thumbprint.is_empty() {
        (c.user, c.password, c.thumbprint) = (x.user, password, x.thumbprint);
    }
    Ok((name, c))
}

/// Was der Agent für den Host braucht. Gespeichert wird davon nur der
/// Prüfwert des neuen Geheimnisses.
pub fn with_secrets(s: &Server, proxy: &str, p: &mut Value) -> Result<()> {
    let id = p["agent_id"].as_str().unwrap_or("").to_owned();
    let (name, c) = access(s, &id, proxy)?;
    (p["name"], p["host"]) = (json!(name), json!(c.host));
    if c.thumbprint.is_empty() {
        p["secret"] = json!("-");
        return Ok(());
    }
    let secret = token()?;
    s.db.exec("UPDATE agents SET secret_hash=? WHERE id=?", (sha(&secret), &id))?;
    (p["secret"], p["user"], p["password"], p["thumbprint"]) = (json!(secret), json!(c.user), json!(c.password), json!(c.thumbprint));
    Ok(())
}

/// Hält fest, was der Agent über den Host herausgefunden hat.
pub fn attached(s: &Server, job: i64, success: bool, found: &Value) -> Result<()> {
    let text = |k: &str| found[k].as_str().unwrap_or("");
    let of = "id=(SELECT json_extract(params,'$.agent_id') FROM jobs WHERE id=?2)";
    if text("about").is_empty() && !text("thumbprint").is_empty() {
        let sql = format!(
            "UPDATE agents SET remote=json_set(remote,'$.unconfirmed',?1) WHERE {of}
             AND COALESCE(json_extract(remote,'$.thumbprint'),'')='' AND json_extract(remote,'$.attach_job')=?2"
        );
        s.db.exec(&sql, (thumbprint(text("thumbprint")), job))?;
        // Verbunden ist noch nichts, so soll der Vorgang auch nicht heißen
        s.db.exec("UPDATE jobs SET params=json_set(params,'$.certificate',json('true')) WHERE id=?", [job])?;
    } else if success {
        s.db.exec(&format!("UPDATE agents SET remote=json_set(remote,'$.about',?1) WHERE {of}"), (text("about"), job))?;
    }
    s.publish("enrolled", &Value::Null);
    Ok(())
}
