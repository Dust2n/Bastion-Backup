//! Zugangsdaten, Suche nach Rechnern und Verteilung des Agents.

use crate::auth::{User, code, sha};
use crate::db::now;
use crate::http::{App, Code, Fail, Reply, Req, fail, json, ok};
use crate::jobs::local;
use crate::ssh::{Ssh, quote};
use crate::state::{Binary, Server, lock};
use crate::tasks::background;
use crate::trust::dial;
use crate::winrm::{self, WinRm};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

// ---------- Zugangsdaten ----------

pub struct Credential {
    windows: bool,
    pub user: String,
    pub secret: String,
}

impl Server {
    pub fn credential(&self, id: i64) -> Result<Credential> {
        let sql = "SELECT kind,username,secret FROM credentials WHERE id=?";
        let row = self.db.row(sql, [id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get::<_, Vec<u8>>(2)?)))?;
        let (kind, user, secret) = row.context("Zugangsdaten nicht gefunden")?;
        Ok(Credential { windows: kind == "windows", user, secret: self.unseal(&secret)? })
    }
}

pub fn credentials(s: &App, _: &Req, _: &User) -> Reply {
    json(&s.db.rows("SELECT id,name,kind,username,created FROM credentials ORDER BY name", [], |r| {
        Ok(json!({"id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?, "username": r.get::<_, String>(3)?,
            "created": r.get::<_, i64>(4)?}))
    })?)
}

pub fn credential_create(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct New {
        name: String,
        kind: String,
        username: String,
        secret: String,
    }
    let q: New = r.json()?;
    if q.name.is_empty() || q.username.is_empty() || q.secret.is_empty() {
        return fail(400, "Name, Benutzer und Passwort/Schlüssel angeben");
    }
    if !["windows", "ssh"].contains(&&*q.kind) {
        return fail(400, "Art muss windows oder ssh sein");
    }
    let sql = "INSERT INTO credentials(name,kind,username,secret,created) VALUES(?,?,?,?,?)";
    s.db.exec(sql, (&q.name, q.kind, &q.username, s.seal(&q.secret)?, now()))?;
    s.db.audit(&u.name, "credential_create", &format!("{} ({})", q.name, q.username));
    ok()
}

pub fn credential_delete(s: &App, r: &Req, u: &User) -> Reply {
    s.db.exec("DELETE FROM credentials WHERE id=?", [r.id()])?;
    s.db.audit(&u.name, "credential_delete", r.param("id"));
    ok()
}

// ---------- Suche im Netz ----------

#[derive(Serialize, Default)]
pub struct Host {
    pub name: String,
    pub ip: String,
    pub os: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_logon: Option<i64>,
    pub smb: bool,
    pub winrm: bool,
    pub ssh: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agent_id: String,
}

fn probe(host: &str, port: u16) -> bool {
    dial(host, port, Duration::from_millis(800)).is_ok()
}

/// Führt `f` für alle Einträge aus, höchstens `n` gleichzeitig.
fn parallel<T: Send, R: Send>(n: usize, all: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let (n, queue) = (n.min(all.len()), Mutex::new(all.into_iter().enumerate().collect::<VecDeque<_>>()));
    let done = Mutex::new(vec![]);
    std::thread::scope(|t| {
        for _ in 0..n {
            t.spawn(|| {
                loop {
                    let Some((i, x)) = lock(&queue).pop_front() else { return };
                    let r = f(x);
                    lock(&done).push((i, r));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    done.sort_by_key(|d| d.0);
    done.into_iter().map(|d| d.1).collect()
}

impl Server {
    /// Trägt ein, auf welchen Rechnern der Agent schon läuft.
    pub fn mark_known(&self, hosts: &mut [Host]) -> Result<()> {
        let (mut names, mut ips) = (HashMap::new(), HashMap::new());
        let sql = "SELECT id,lower(hostname),ips FROM agents WHERE removed=0 AND imported=0 AND proxy=''";
        let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?));
        for (id, name, list) in self.db.rows(sql, [], row)? {
            for ip in serde_json::from_str::<Option<Vec<String>>>(&list).ok().flatten().unwrap_or_default() {
                ips.insert(ip, id.clone());
            }
            names.insert(name, id);
        }
        for h in hosts {
            let short = h.name.to_lowercase();
            let short = if h.name.parse::<IpAddr>().is_ok() { "" } else { short.split('.').next().unwrap_or("") };
            h.agent_id = names.get(short).filter(|_| !short.is_empty()).or_else(|| ips.get(&h.ip)).cloned().unwrap_or_default();
        }
        Ok(())
    }
}

/// Die Rechneradressen eines Netzes wie `192.0.2.0/24`.
fn network(cidr: &str) -> Result<Vec<Ipv4Addr>> {
    let bad = "IPv4-Netz im Format 192.168.1.0/24 angeben";
    let (ip, bits) = cidr.trim().split_once('/').context(bad)?;
    let (ip, bits): (Ipv4Addr, u32) = (ip.parse().context(bad)?, bits.parse().context(bad)?);
    ensure!(bits <= 32, bad);
    ensure!(bits >= 20, "Netz zu groß (maximal /20)");
    let count = 1u32 << (32 - bits);
    let first = ip.to_bits() & !(count - 1);
    // Die erste und die letzte Adresse gehören dem Netz selbst
    let hosts = if count > 2 { 1..count - 1 } else { 0..count };
    Ok(hosts.map(|i| Ipv4Addr::from_bits(first + i)).collect())
}

/// Name zu einer Adresse, so wie dieser Rechner ihn auflöst.
fn name_of(ip: &str) -> String {
    let out = std::process::Command::new("getent").args(["hosts", ip]).output();
    let out = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    out.split_whitespace().nth(1).unwrap_or("").trim_end_matches('.').to_owned()
}

pub fn scan(s: &App, r: &Req, _: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Net {
        cidr: String,
    }
    let all = network(&r.json::<Net>()?.cidr).code(400)?;
    let found = parallel(128, all, |ip| {
        let ip = ip.to_string();
        let mut h = Host { smb: probe(&ip, 445), winrm: probe(&ip, 5985), ssh: probe(&ip, 22), ..Host::default() };
        h.os = if h.smb || h.winrm { "Windows" } else { "Linux/Unix" }.into();
        (h.smb || h.winrm || h.ssh).then(|| Host { name: name_of(&ip), ip, ..h })
    });
    let mut hosts: Vec<_> = found.into_iter().flatten().collect();
    s.mark_known(&mut hosts)?;
    json(&hosts)
}

// ---------- Verteilung ----------

pub fn list(s: &App, _: &Req, _: &User) -> Reply {
    json(&s.db.rows("SELECT id,target,method,status,message,agent_id,created,updated FROM rollouts ORDER BY id DESC LIMIT 500", [], |r| {
        Ok(json!({"id": r.get::<_, i64>(0)?, "target": r.get::<_, String>(1)?, "method": r.get::<_, String>(2)?, "status": r.get::<_, String>(3)?,
            "message": r.get::<_, String>(4)?, "untrusted": r.get::<_, String>(4)? == UNTRUSTED,
            "agent_id": r.get::<_, String>(5)?, "created": r.get::<_, i64>(6)?, "updated": r.get::<_, i64>(7)?}))
    })?)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Request {
    targets: Vec<String>,
    method: String,
    cred_id: i64,
    plan_id: i64,
    group: String,
    /// Auch Rechner, deren Zertifikat dieser Server nicht vertraut
    unverified: bool,
    /// "hyperv" oder "proxmox": auch prüfen, ob es so ein Host ist
    role: String,
}

impl Request {
    fn read(s: &Server, r: &Req) -> Result<(Self, Credential), crate::http::Fail> {
        let mut q: Self = r.json()?;
        q.targets = q.targets.iter().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect();
        if q.targets.is_empty() {
            return fail(400, "Mindestens einen Rechner auswählen");
        }
        if q.method.is_empty() {
            q.method = "auto".into();
        }
        let c = s.credential(q.cred_id).code(400)?;
        Ok((q, c))
    }
}

pub fn create(s: &App, r: &Req, u: &User) -> Reply {
    let (q, _) = Request::read(s, r)?;
    let sql = "INSERT INTO rollouts(target,method,cred_id,plan_id,grp,unverified,status,created,updated) VALUES(?,?,?,?,?,?,'queued',?,?)";
    let add = |t: &String| s.db.insert(sql, (t, &q.method, q.cred_id, q.plan_id, &q.group, q.unverified, now(), now()));
    let ids = q.targets.iter().map(add).collect::<rusqlite::Result<Vec<_>>>()?;
    s.db.audit(
        &u.name,
        "rollout",
        &format!("{} Rechner ({}{})", ids.len(), q.method, if q.unverified { ", Zertifikat ignoriert" } else { "" }),
    );
    let n = ids.len();
    start(s, ids, None);
    json(&json!({"queued": n}))
}

/// Bindet Rechner in einem Schritt an: Erst wenn überall alles passt, richtet
/// der Server den Agent ein. Die Zugangsdaten speichert er dabei nicht.
pub fn connect(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct New {
        targets: Vec<String>,
        role: String,
        user: String,
        password: String,
        /// WinRM auch ohne Zertifikat, dem dieser Server vertraut
        unverified: bool,
    }
    let q: New = r.json()?;
    let mut targets: Vec<_> = q.targets.iter().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect();
    targets.dedup();
    if targets.is_empty() || targets.len() > 64 || q.user.trim().is_empty() || q.password.is_empty() {
        return fail(400, "Adresse, Benutzer und Passwort angeben");
    }
    let windows = match &*q.role {
        "windows" | "hyperv" => true,
        "linux" | "proxmox" => false,
        _ => return fail(400, "unbekannte Art von System"),
    };
    let mut hosts: Vec<_> = targets.iter().map(|t| Host { name: t.clone(), ip: t.clone(), ..Host::default() }).collect();
    s.mark_known(&mut hosts)?;
    if let Some(h) = hosts.iter().find(|h| !h.agent_id.is_empty()) {
        return fail(400, format!("{} ist schon angebunden", h.name));
    }
    let c = Credential { windows, user: q.user.trim().to_owned(), secret: q.password };
    let how = if windows { "winrm" } else { "ssh" };
    let ask = Request { method: how.into(), role: q.role, ..Request::default() };
    let examine = |list: &[String]| -> Result<Vec<Check>, Fail> {
        if windows && !q.unverified {
            let open = parallel(16, list.to_vec(), |t| (!winrm::trusted(&t) && probe(&t, 5985)).then_some(t));
            if let Some(t) = open.into_iter().flatten().next() {
                return fail(
                    409,
                    format!("{t} weist sich nicht mit einem Zertifikat aus, dem dieser Server vertraut (WinRM über HTTPS, Port 5986)"),
                );
            }
        }
        let all = parallel(16, list.to_vec(), |t| Check::run(s, t, &ask, &c));
        let wrong = all.iter().filter(|k| !k.ok).map(|k| {
            let bad = k.steps.iter().filter(|x| x["ok"] == false).map(|x| x["detail"].as_str().unwrap_or(""));
            format!("{}: {}", k.target, bad.collect::<Vec<_>>().join(" · "))
        });
        let wrong = wrong.collect::<Vec<_>>();
        if wrong.is_empty() { Ok(all) } else { fail(400, wrong.join("\n")) }
    };
    let first = examine(&targets)?;
    if first.iter().any(|k| !k.nodes.is_empty()) {
        // Statt des Clusters kommen seine Hosts an die Reihe, jeder mit eigener
        // Prüfung. Angebundene bleiben, wie sie sind.
        targets = first.iter().filter(|k| k.nodes.is_empty()).map(|k| k.target.clone()).collect();
        let mut nodes: Vec<Vec<String>> = vec![];
        for n in first.into_iter().flat_map(|k| k.nodes) {
            if !targets.iter().chain(nodes.iter().map(|x| &x[0])).any(|t| short(t) == short(&n[0])) {
                nodes.push(n);
            }
        }
        let mut hosts: Vec<_> = nodes.iter().map(|n| Host { name: n[0].clone(), ip: n[0].clone(), ..Host::default() }).collect();
        s.mark_known(&mut hosts)?;
        nodes = nodes.into_iter().zip(hosts).filter(|x| x.1.agent_id.is_empty()).map(|x| x.0).collect();
        // Kennt dieser Server die Namen nicht, geht es über die Adressen
        let open = |t: &String| probe(t, 5985) || probe(t, 5986);
        let nodes = parallel(16, nodes, |n| n.iter().find(|t| open(t)).unwrap_or(&n[0]).clone());
        if !nodes.is_empty() {
            examine(&nodes)?;
        }
        targets.extend(nodes);
        if targets.is_empty() {
            return fail(400, "Alle Hosts dieses Clusters sind schon angebunden");
        }
    }
    let sql = "INSERT INTO rollouts(target,method,cred_id,plan_id,grp,status,created,updated) VALUES(?,?,0,0,'','queued',?,?)";
    let ids = targets.iter().map(|t| s.db.insert(sql, (t, how, now(), now()))).collect::<rusqlite::Result<Vec<_>>>()?;
    s.db.audit(&u.name, "rollout", &format!("{} ({how})", targets.join(", ")));
    start(s, ids.clone(), Some(c));
    json(&json!({"ids": ids}))
}

pub fn retry(s: &App, r: &Req, u: &User) -> Reply {
    if r.has_query("unverified") {
        s.db.exec("UPDATE rollouts SET unverified=1 WHERE id=? AND status IN ('waiting','failed')", [r.id()])?;
        s.db.audit(&u.name, "rollout", &format!("{} (Zertifikat ignoriert)", r.id()));
    }
    // Von Hand beginnt die Zeit für neue Versuche von vorn
    let sql = "UPDATE rollouts SET status='queued',message='',attempts=0,next_try=0,created=?1,updated=?1 WHERE id=?2 AND status IN ('waiting','failed')";
    if s.db.exec(sql, (now(), r.id()))? > 0 {
        start(s, vec![r.id()], None);
    }
    ok()
}

pub fn delete(s: &App, r: &Req, _: &User) -> Reply {
    s.db.exec("DELETE FROM rollouts WHERE id=?", [r.id()])?;
    ok()
}

/// Ohne `given` gelten die gespeicherten Zugangsdaten der Verteilung.
fn start(s: &App, ids: Vec<i64>, given: Option<Credential>) {
    background(s, "Verteilung", move |s| {
        parallel(8, ids, |id| {
            if let Err(e) = push(s, id, given.as_ref()) {
                log!("Verteilung {id}: {e:#}");
            }
        });
        Ok(())
    });
}

/// Beginnt fällige Versuche neu.
pub fn due(s: &App) -> Result<()> {
    let sql = "UPDATE rollouts SET status='queued',updated=?1 WHERE status='waiting' AND next_try<=?1 RETURNING id";
    let ids: Vec<i64> = s.db.column(sql, [now()])?;
    if !ids.is_empty() {
        start(s, ids, None);
    }
    Ok(())
}

/// Der Rechner ist aus oder noch nicht im Netz. Das kann sich ändern.
#[derive(Debug)]
struct Unreachable;

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Weder SMB (445), WinRM (5985) noch SSH (22) erreichbar – Rechner aus oder Firewall")
    }
}

impl std::error::Error for Unreachable {}

fn passing(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Unreachable>() || c.is::<std::io::Error>())
}

impl Server {
    fn rollout_status(&self, id: i64, status: &str, message: &str) -> Result<()> {
        // Der Agent kann sich schon gemeldet haben, bevor die Verteilung ihren
        // letzten Schritt meldet
        let sql = "UPDATE rollouts SET status=?1,message=?2,updated=?3 WHERE id=?4 AND (status<>'done' OR ?1<>'running')";
        if self.db.exec(sql, (status, message, now(), id))? > 0 {
            self.publish("rollout", &json!({"id": id, "status": status, "message": message}));
        }
        Ok(())
    }

    /// Unerreichbare Rechner versucht der Server später noch einmal. Ein
    /// falsches Passwort muss dagegen jemand berichtigen.
    fn rollout_failed(&self, id: i64, e: &anyhow::Error) -> Result<()> {
        let (hours, every) = (self.db.setting_int("rollout_retry_hours", 24), self.db.setting_int("rollout_retry_minutes", 15));
        if !passing(e) || hours <= 0 || every <= 0 {
            return self.rollout_status(id, "failed", &format!("{e:#}"));
        }
        let row =
            self.db.row("SELECT attempts+1,created FROM rollouts WHERE id=?", [id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        let Some((attempts, created)) = row else { return Ok(()) };
        let next = now() + every * 60;
        self.db.exec("UPDATE rollouts SET attempts=?,next_try=? WHERE id=?", (attempts, next, id))?;
        if next > created + hours * 3600 {
            return self.rollout_status(id, "failed", &format!("{e:#} (nach {attempts} Versuchen in {hours} h aufgegeben)"));
        }
        self.rollout_status(id, "waiting", &format!("{e:#} – neuer Versuch um {} (Versuch {})", local(next, "%H:%M"), attempts + 1))
    }

    fn agent_program(&self, platform: &str) -> Result<Binary> {
        let b = lock(&self.binaries).get(platform).cloned();
        b.with_context(|| format!("Agent-Programm fehlt in data/agents/{platform}/"))
    }
}

const UNTRUSTED: &str = "Dieser Server vertraut dem Zertifikat des Rechners nicht oder der Rechner hat keines. Entweder das Zertifikat ignorieren oder WinRM über HTTPS (5986) mit einem vertrauenswürdigen Zertifikat einrichten";

/// WinRM wählt der Server nur mit einem Zertifikat, dem er vertraut. Sonst
/// könnte der Rechner die Anmeldung weiterreichen.
fn method(target: &str, c: &Credential, unverified: bool) -> Option<&'static str> {
    if !c.windows {
        return probe(target, 22).then_some("ssh");
    }
    (winrm::trusted(target) || unverified && has_winrm(target)).then_some("winrm")
}

fn has_winrm(target: &str) -> bool {
    probe(target, 5985) || probe(target, 5986)
}

fn push(s: &App, id: i64, given: Option<&Credential>) -> Result<()> {
    let sql = "SELECT target,method,cred_id,plan_id,grp,unverified FROM rollouts WHERE id=?";
    let row = |r: &rusqlite::Row| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, bool>(5)?))
    };
    let Some((target, mut how, cred, plan, group, unverified)) = s.db.row(sql, [id], row)? else { return Ok(()) };
    let mut work = || -> Result<()> {
        let stored;
        let c = match given {
            Some(c) => c,
            None => {
                stored = s.credential(cred)?;
                &stored
            }
        };
        if how == "auto" {
            s.rollout_status(id, "running", "prüfe erreichbare Dienste")?;
            how = match method(&target, c, unverified) {
                Some(m) => m.into(),
                None if c.windows && has_winrm(&target) => bail!(UNTRUSTED),
                None => return Err(Unreachable.into()),
            };
        }
        let token = format!("{}-{}-{}", code::<6>()?, code::<6>()?, code::<6>()?);
        let sql = "INSERT INTO tokens(hash,label,grp,plan_id,created,expires,uses) VALUES(?,?,?,?,?,?,1)";
        s.db.exec(sql, (sha(&token), format!("rollout:{target}"), &group, plan, now(), now() + 86400))?;
        s.db.exec("UPDATE rollouts SET method=?,token_hash=? WHERE id=?", (&how, sha(&token), id))?;
        s.rollout_status(id, "running", &format!("verbinde ({how})"))?;
        let step = |m: &str| s.rollout_status(id, "running", m);
        match &*how {
            "winrm" => push_winrm(s, &target, c, &token, &step)?,
            "ssh" => push_ssh(s, &target, c, &token, &step)?,
            "smb" => bail!("SMB-Verteilung ist nur möglich, wenn der Server unter Windows läuft; bitte WinRM verwenden"),
            _ => bail!("unbekannte Methode {how}"),
        }
        step("installiert, warte auf Anmeldung")
    };
    if let Err(e) = work() {
        if given.is_some() {
            return s.rollout_status(id, "failed", &format!("{e:#}"));
        }
        return s.rollout_failed(id, &e);
    }
    for _ in 0..60 {
        match s.db.get::<String>("SELECT agent_id FROM rollouts WHERE id=?", [id])? {
            None => return Ok(()),
            Some(a) if a.is_empty() => std::thread::sleep(Duration::from_secs(1)),
            Some(_) => return s.rollout_status(id, "done", "Agent installiert und angemeldet"),
        }
    }
    let url = s.public_url();
    s.rollout_status(id, "failed", &format!("installiert, aber der Agent hat sich nicht angemeldet – erreicht der Rechner {url}?"))
}

fn first_line(s: &str) -> &str {
    s.trim().lines().next().unwrap_or("")
}

fn last_line(s: &str) -> &str {
    s.trim().lines().next_back().unwrap_or("").trim()
}

/// Wert in einer PowerShell-Zeichenkette.
fn ps(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

/// Lädt den Agent von diesem Server, prüft dabei dessen Zertifikat, und
/// richtet ihn ein.
fn push_winrm(s: &App, target: &str, c: &Credential, token: &str, step: &dyn Fn(&str) -> Result<()>) -> Result<()> {
    s.agent_program("windows-amd64")?;
    let mut w = WinRm::connect(target, c, Duration::from_secs(600))?;
    step("installiere über WinRM")?;
    let (url, print) = (s.public_url(), s.fingerprint());
    let script = format!(
        "$ErrorActionPreference='Stop'
[Net.ServicePointManager]::SecurityProtocol=[Net.SecurityProtocolType]::Tls12
[Net.ServicePointManager]::ServerCertificateValidationCallback={{param($a,$c) ([BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($c.GetRawCertData())).Replace('-','').ToLower() -eq {print})}}
$exe = Join-Path $env:TEMP 'bastion-agent-setup.exe'
(New-Object Net.WebClient).DownloadFile({file}, $exe)
& $exe install --server {url} --token {token} --fingerprint {print}
$rc = $LASTEXITCODE
Remove-Item $exe -Force -ErrorAction SilentlyContinue
exit $rc",
        print = ps(&print),
        file = ps(&format!("{url}/dl/agents/windows-amd64/bastion-agent.exe")),
        url = ps(&url),
        token = ps(token)
    );
    let r = w.powershell(&script).context("WinRM")?;
    ensure!(r.code == 0, "Installation fehlgeschlagen (Code {}): {} {}", r.code, r.stdout, first_line(&r.stderr));
    Ok(())
}

fn platform(ssh: &Ssh) -> Result<String> {
    let (arch, _) = ssh.run("uname -m", b"").context("uname")?;
    Ok(match &*arch {
        "x86_64" => "linux-amd64".into(),
        "aarch64" | "arm64" => "linux-arm64".into(),
        _ => format!("linux-{arch}"),
    })
}

fn push_ssh(s: &App, target: &str, c: &Credential, token: &str, step: &dyn Fn(&str) -> Result<()>) -> Result<()> {
    let ssh = Ssh::connect(s, target, c)?;
    let b = s.agent_program(&platform(&ssh)?)?;
    let data = std::fs::read(s.dir.join(&b.path))?;
    step("übertrage Agent")?;
    // Nur der Inhaber kann den Ordner öffnen, deshalb kann niemand die Datei
    // vor dem Start austauschen
    let (dir, rc) = ssh.run("umask 077 && mktemp -d", b"")?;
    ensure!(rc == 0 && dir.starts_with('/'), "Übertragung fehlgeschlagen: {dir}");
    let (folder, file) = (quote(&dir), quote(&format!("{dir}/bastion-agent")));
    let work = || -> Result<()> {
        let (out, rc) = ssh.run(&format!("cat > {file} && chmod 700 {file} && sha256sum {file}"), &data)?;
        ensure!(rc == 0 && out.starts_with(&b.sha256), "Übertragung fehlgeschlagen: {out}");
        step("installiere")?;
        let args = [s.public_url(), token.to_owned(), s.fingerprint()].map(|a| quote(&a));
        let (out, rc) = ssh.root(&format!("{file} install --server {} --token {} --fingerprint {}", args[0], args[1], args[2]))?;
        ensure!(rc == 0, "Installation (Code {rc}): {out}");
        Ok(())
    };
    let r = work();
    let _ = ssh.run(&format!("rm -rf {folder}"), b"");
    r
}

// ---------- Prüfung vorab ----------

/// Name ohne Domäne, zum Vergleichen. Eine Adresse bleibt ganz.
fn short(name: &str) -> String {
    let name = name.to_lowercase();
    if name.parse::<IpAddr>().is_ok() { name } else { name.split('.').next().unwrap_or("").to_owned() }
}

/// Die Angaben eines Windows-Clusters. Sie stehen auf jedem Host in der
/// Registry, ein PowerShell-Modul dafür ist nicht immer da.
const CLUSTER: &str = r#"
$c = Get-ItemProperty HKLM:\Cluster -ErrorAction SilentlyContinue
if ($c) {
  "cluster=$($c.ClusterName)"
  'domain=' + (Get-WmiObject Win32_ComputerSystem).Domain
  'ips=' + (@(Get-ChildItem HKLM:\Cluster\Resources | ForEach-Object { (Get-ItemProperty "$($_.PSPath)\Parameters" -ErrorAction SilentlyContinue).Address }) -join ' ')
  $i = @(Get-ChildItem HKLM:\Cluster\NetworkInterfaces | ForEach-Object { Get-ItemProperty $_.PSPath })
  'nodes=' + (@(Get-ChildItem HKLM:\Cluster\Nodes | ForEach-Object { $n = $_.PSChildName; (@((Get-ItemProperty $_.PSPath).NodeName) + @($i | Where-Object { $_.Node -eq $n } | ForEach-Object { $_.Address })) -join ' ' }) -join ';')
}"#;

/// Die Hosts des Clusters, wenn `target` seine Adresse ist. `ips` ist, wohin
/// der Name führt.
fn cluster_nodes(target: &str, ips: &[String], get: impl Fn(&str) -> String) -> Vec<Vec<String>> {
    let (name, own, domain) = (get("cluster"), get("ips"), get("domain"));
    let its = |ip: &str| own.split(' ').any(|x| !x.is_empty() && x == ip);
    if name.is_empty() || !(short(target) == name.to_lowercase() || its(target) || ips.iter().any(|ip| its(ip))) {
        return vec![];
    }
    let node = |n: &str| {
        let (name, rest) = n.split_once(' ').unwrap_or((n, ""));
        let full = (!domain.is_empty()).then(|| format!("{name}.{domain}"));
        full.into_iter().chain([name.to_owned()]).chain(rest.split(' ').filter(|x| !x.is_empty()).map(str::to_owned)).collect()
    };
    get("nodes").split(';').filter(|n| !n.trim().is_empty()).map(|n| node(n.trim())).collect()
}

#[derive(Serialize)]
struct Check {
    target: String,
    method: String,
    ok: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    agent_id: String,
    steps: Vec<serde_json::Value>,
    /// Hosts des Clusters, wenn die Adresse ihm gehört und keinem davon: je
    /// Host die möglichen Adressen, die beste zuerst.
    #[serde(skip)]
    nodes: Vec<Vec<String>>,
}

impl Check {
    fn run(s: &App, target: String, q: &Request, c: &Credential) -> Self {
        let mut k = Self { target, method: String::new(), ok: true, agent_id: String::new(), steps: vec![], nodes: vec![] };
        if let Err((name, e)) = examine(s, &mut k, q, c) {
            k.bad(name, e);
        }
        k
    }

    fn good(&mut self, name: &str, detail: impl Into<String>) {
        self.steps.push(json!({"name": name, "ok": true, "detail": detail.into()}));
    }

    fn bad(&mut self, name: &str, e: impl std::fmt::Display) {
        self.ok = false;
        self.steps.push(json!({"name": name, "ok": false, "detail": format!("{e:#}")}));
    }
}

/// Prüft alles, was eine Verteilung braucht, ohne am Rechner etwas zu ändern.
pub fn check(s: &App, r: &Req, _: &User) -> Reply {
    let (q, c) = Request::read(s, r)?;
    if q.targets.len() > 256 {
        return fail(400, "höchstens 256 Rechner auf einmal prüfen");
    }
    let mut hosts: Vec<_> = q.targets.iter().map(|t| Host { name: t.clone(), ip: t.clone(), ..Host::default() }).collect();
    s.mark_known(&mut hosts)?;
    let mut out = parallel(16, q.targets.clone(), |t| Check::run(s, t, &q, &c));
    for (k, h) in out.iter_mut().zip(hosts) {
        k.agent_id = h.agent_id;
    }
    json(&out)
}

fn examine(s: &App, k: &mut Check, q: &Request, c: &Credential) -> Result<(), (&'static str, anyhow::Error)> {
    let target = k.target.clone();
    if target.parse::<IpAddr>().is_err() {
        let found = (&*target, 0).to_socket_addrs().ok();
        let mut ips: Vec<_> = found.into_iter().flatten().map(|a| a.ip().to_string()).collect();
        ips.dedup();
        if ips.is_empty() {
            return Err(("Namensauflösung", anyhow!("{target} ist im DNS nicht bekannt – Namen prüfen oder IP-Adresse verwenden")));
        }
        k.good("Namensauflösung", ips.join(", "));
    }
    let [smb, plain, tls, ssh] = [445, 5985, 5986, 22].map(|p| probe(&target, p));
    let rm = plain || tls;
    let open: Vec<_> =
        [(smb, "SMB 445"), (plain, "WinRM 5985"), (tls, "WinRM 5986"), (ssh, "SSH 22")].into_iter().filter(|p| p.0).map(|p| p.1).collect();
    if open.is_empty() {
        let e = "weder SMB (445), WinRM (5985, 5986) noch SSH (22) erreichbar – Rechner aus oder Firewall";
        return Err(("Erreichbarkeit", anyhow!(e)));
    }
    k.good("Erreichbarkeit", format!("offen: {}", open.join(", ")));
    k.method = if q.method == "auto" { method(&target, c, q.unverified).unwrap_or("").into() } else { q.method.clone() };
    let wrong = |e: &str| Err(("Methode", anyhow!("{e}")));
    match &*k.method {
        "smb" => return Err(("SMB", anyhow!("nur mit Windows-Server möglich"))),
        "winrm" if !rm => {
            return wrong("WinRM (5985) nicht erreichbar – auf dem Rechner \"winrm quickconfig\" ausführen");
        }
        "winrm" => {
            if let Err(e) = s.agent_program("windows-amd64") {
                k.bad("Agent-Programm", e);
            }
            examine_winrm(s, k, c, q.role == "hyperv").map_err(|e| ("Anmeldung (WinRM)", e))?;
        }
        "ssh" if !ssh => return wrong("SSH (22) nicht erreichbar"),
        "ssh" if q.role == "hyperv" => {
            return Err(("Hyper-V", anyhow!("Hyper-V-Hosts sind Windows-Rechner: Windows-Zugangsdaten und WinRM verwenden")));
        }
        "ssh" => examine_ssh(s, k, c, q.role == "proxmox").map_err(|e| ("Anmeldung (SSH)", e))?,
        "" if c.windows && rm => return wrong(UNTRUSTED),
        "" if c.windows => return wrong("Windows-Zugangsdaten, aber WinRM ist nicht erreichbar"),
        "" => return wrong("SSH-Zugangsdaten, aber Port 22 ist zu"),
        m => return wrong(&format!("unbekannte Methode {m}")),
    }
    Ok(())
}

/// Wohin sich Agents verbinden.
fn server_address(s: &Server) -> (String, String) {
    let url = s.public_url();
    let rest = url.split_once("://").map_or(&*url, |p| p.1).split('/').next().unwrap_or("");
    match rest.rsplit_once(':').filter(|p| !p.1.contains(']')) {
        Some((h, p)) => (h.trim_matches(['[', ']']).to_owned(), p.to_owned()),
        None => (rest.trim_matches(['[', ']']).to_owned(), "443".into()),
    }
}

/// Ein unbekannter Name und ein gesperrter Port brauchen verschiedene Abhilfe.
fn reach(s: &Server, k: &mut Check, result: &str) {
    let ((host, port), target, name) = (server_address(s), k.target.clone(), "Verbindung Rechner → Server");
    let why = match result {
        "ok" => return k.good(name, format!("{host}:{port} erreichbar")),
        "unknown" => return k.good(name, "nicht prüfbar (weder curl noch bash vorhanden)"),
        "dns" if s.db.setting("public_url", "").is_empty() => format!(
            "{target} kann den Namen {host} nicht auflösen. Unter Verwaltung → Allgemein die „Adresse für Agenten“ eintragen, mit IP-Adresse oder DNS-Namen (z. B. https://192.168.1.10:{port}); bisher wird der Rechnername des Servers verwendet"
        ),
        "dns" => format!(
            "{target} kann den Namen {host} nicht auflösen – DNS-Eintrag anlegen oder unter Verwaltung → Allgemein die „Adresse für Agenten“ mit IP-Adresse eintragen"
        ),
        _ => {
            let why = if ["", "timeout", "fail"].contains(&result) { "Zeitüberschreitung" } else { result };
            format!(
                "{target} erreicht {host}:{port} nicht ({why}) – Firewall auf dem Server (z. B. sudo ufw allow {port}/tcp) bzw. im Netz prüfen"
            )
        }
    };
    k.bad(name, why);
}

fn examine_winrm(s: &App, k: &mut Check, c: &Credential, hyperv: bool) -> Result<()> {
    let mut w = WinRm::connect(&k.target, c, Duration::from_secs(60))?;
    let (host, port) = server_address(s);
    let script = format!(
        "$p = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
\"admin=\" + $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$hv = Get-Service vmms -ErrorAction SilentlyContinue
\"hyperv=\" + $(if ($hv) {{ $hv.Status }} else {{ 'none' }})
$h = {}
try {{ [void][Net.Dns]::GetHostAddresses($h); $dns = $true }} catch {{ $dns = $false; 'server=dns' }}
if ($dns) {{
  try {{ $t = New-Object Net.Sockets.TcpClient; $a = $t.BeginConnect($h, {}, $null, $null)
    if (-not $a.AsyncWaitHandle.WaitOne(5000)) {{ 'server=timeout' }} else {{ $t.EndConnect($a); 'server=ok' }}
    $t.Close()
  }} catch {{ 'server=' + $_.Exception.InnerException.Message }}
}}{}",
        ps(&host),
        port.parse::<u16>().unwrap_or(443),
        if hyperv { CLUSTER } else { "" }
    );
    let r = w.powershell(&script)?;
    k.good("Anmeldung (WinRM)", "Befehle können ausgeführt werden");
    let values: HashMap<_, _> = r.stdout.lines().filter_map(|l| l.trim().split_once('=')).collect();
    let get = |key: &str| values.get(key).copied().unwrap_or("");
    if get("admin") == "True" {
        k.good("Adminrechte", "vorhanden");
    } else {
        k.bad("Adminrechte", format!("Konto ist auf {} kein Administrator {}", k.target, first_line(&r.stderr)));
    }
    match get("hyperv") {
        _ if !hyperv => {}
        "Running" => k.good("Hyper-V", "Rolle installiert, Verwaltungsdienst läuft"),
        "none" | "" => k.bad("Hyper-V", "Rolle nicht installiert (Dienst vmms fehlt)"),
        x => k.bad("Hyper-V", format!("Rolle installiert, aber der Verwaltungsdienst vmms läuft nicht ({x})")),
    }
    let ips: Vec<_> = (&*k.target, 0).to_socket_addrs().into_iter().flatten().map(|a| a.ip().to_string()).collect();
    k.nodes = cluster_nodes(&k.target, &ips, |key| get(key).to_owned());
    if !k.nodes.is_empty() {
        let names: Vec<_> = k.nodes.iter().map(|n| &*n[0]).collect();
        k.good("Cluster", format!("{}: {}", get("cluster"), names.join(", ")));
    }
    reach(s, k, get("server"));
    Ok(())
}

fn examine_ssh(s: &App, k: &mut Check, c: &Credential, proxmox: bool) -> Result<()> {
    let ssh = Ssh::connect(s, &k.target, c)?;
    k.good("Anmeldung (SSH)", format!("angemeldet als {}", c.user));
    let platform = platform(&ssh)?;
    match s.agent_program(&platform) {
        Ok(_) => k.good("Agent-Programm", platform),
        Err(e) => k.bad("Agent-Programm", e),
    }
    if proxmox && ssh.run("test -d /etc/pve", b"")?.1 != 0 {
        k.bad("Proxmox VE", "auf diesem Rechner läuft kein Proxmox VE");
    }
    let (out, rc) = ssh.root("id -u")?;
    if rc == 0 && last_line(&out) == "0" {
        k.good("Root-Rechte", if c.user == "root" { "über root" } else { "über sudo" });
    } else {
        let hint = "Konto in die sudo-Gruppe aufnehmen bzw. bei Schlüsseln NOPASSWD";
        k.bad("Root-Rechte", format!("sudo nicht möglich ({}) – {hint}", first_line(&out)));
    }
    let (host, port) = server_address(s);
    let (name, at) = (quote(&host), if host.contains(':') { format!("[{host}]") } else { host.clone() });
    // getent beantwortet Namen, für Adressen bräuchte es einen Eintrag rückwärts
    let dns = if host.parse::<IpAddr>().is_ok() {
        String::new()
    } else {
        format!("if command -v getent >/dev/null 2>&1 && ! getent hosts {name} >/dev/null 2>&1; then echo dns; exit; fi; ")
    };
    let test = format!(
        "{dns}if command -v curl >/dev/null 2>&1; then curl -sk -o /dev/null --max-time 5 {} && echo ok || echo fail
elif command -v bash >/dev/null 2>&1; then timeout 5 bash -c {} && echo ok || echo fail; else echo unknown; fi",
        quote(&format!("https://{at}:{port}/")),
        quote(&format!("exec 3<>/dev/tcp/{host}/{port}"))
    );
    reach(s, k, last_line(&ssh.run(&test, b"")?.0));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks() {
        let n = |c: &str| network(c).map(|v| (v.len(), v[0].to_string()));
        assert_eq!(n("192.0.2.77/24").unwrap(), (254, "192.0.2.1".into()));
        assert_eq!(n("192.0.2.4/31").unwrap(), (2, "192.0.2.4".into()));
        assert_eq!(n("192.0.2.4/32").unwrap(), (1, "192.0.2.4".into()));
        for bad in ["192.0.2.0", "192.0.2.0/19", "192.0.2.0/33", "2001:db8::/64", ""] {
            assert!(network(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn finds_cluster_nodes() {
        let get = |key: &str| {
            let v = match key {
                "cluster" => "HVCL",
                "domain" => "lab.test",
                "ips" => "192.0.2.20  192.0.2.30",
                "nodes" => "HV01 198.51.100.1 192.0.2.21;HV02",
                _ => "",
            };
            v.to_owned()
        };
        let want = [vec!["HV01.lab.test", "HV01", "198.51.100.1", "192.0.2.21"], vec!["HV02.lab.test", "HV02"]];
        for t in ["hvcl.lab.test", "HVCL", "192.0.2.20", "192.0.2.30"] {
            assert_eq!(cluster_nodes(t, &[], get), want, "{t}");
        }
        assert_eq!(cluster_nodes("alias.lab.test", &["192.0.2.20".into()], get), want);
        // Ein Host selbst bleibt allein, auch wenn er gerade den Cluster führt
        assert!(cluster_nodes("hv01.lab.test", &["192.0.2.21".into()], get).is_empty());
        assert!(cluster_nodes("hvcl", &[], |_| String::new()).is_empty());
        assert_eq!((short("HV01.lab.test"), short("192.0.2.1")), ("hv01".into(), "192.0.2.1".into()));
    }

    #[test]
    fn keeps_order() {
        assert_eq!(parallel(8, (0..100).collect(), |i| i * 2), (0..100).map(|i| i * 2).collect::<Vec<_>>());
        assert!(parallel(8, vec![], |i: i32| i).is_empty());
    }
}
