//! Anmeldung von Personen, Agents und Rettungssystemen.

use crate::db::now;
use crate::directory::{self, Denied};
use crate::http::{App, Code, Fail, Reply, Req, fail, json, ok};
use crate::state::Server;
use anyhow::{Context, Result, ensure};
use axum::http::{HeaderValue, Method, header};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use bastion_core::{model::Id, random};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub fn sha(s: &str) -> String {
    Id::of(s.as_bytes()).to_string()
}

pub fn token() -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random::<32>()?))
}

/// Code zum Abtippen, ohne leicht verwechselbare Zeichen.
pub fn code<const N: usize>() -> Result<String> {
    const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    Ok(random::<N>()?.iter().map(|b| LETTERS[*b as usize % LETTERS.len()] as char).collect())
}

/// Kennung eines Agents.
pub fn agent_id() -> Result<String> {
    Ok(format!("{:016x}", u64::from_be_bytes(random()?)))
}

/// Vergleicht, ohne über die Dauer etwas zu verraten.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn argon(pw: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let p = argon2::Params::new(64 * 1024, 2, 2, Some(32)).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut h = [0; 32];
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, p);
    a.hash_password_into(pw.as_bytes(), salt, &mut h).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(h)
}

pub fn hash_password(pw: &str) -> Result<String> {
    let salt = random::<16>()?;
    Ok(format!("argon2id${}${}", STANDARD_NO_PAD.encode(salt), STANDARD_NO_PAD.encode(argon(pw, &salt)?)))
}

pub fn check_password(stored: &str, pw: &str) -> bool {
    let check = || {
        let (salt, want) = stored.strip_prefix("argon2id$")?.split_once('$')?;
        let got = argon(pw, &STANDARD_NO_PAD.decode(salt).ok()?).ok()?;
        Some(same(&got, &STANDARD_NO_PAD.decode(want).ok()?))
    };
    check().unwrap_or(false)
}

// ---------- Rechte ----------

#[derive(Clone, Copy, PartialEq)]
pub enum Right {
    Viewer,
    Files,
    Operator,
    Restore,
    Admin,
    Super,
}

pub fn role_name(role: &str) -> Option<&'static str> {
    Some(match role {
        "viewer" => "Auditor",
        "restore" => "Restore-Operator",
        "operator" => "Backup-Operator",
        "admin" => "Administrator",
        "super" => "Superadministrator",
        _ => return None,
    })
}

impl Right {
    /// Rollen mit diesem Recht, die niedrigste zuerst. Dateien darf auch der
    /// Backup-Operator zurückspielen, ganze Maschinen nur der Restore-Operator.
    fn roles(self) -> &'static [&'static str] {
        match self {
            Self::Viewer => &["viewer", "restore", "operator", "admin", "super"],
            Self::Files => &["restore", "operator", "admin", "super"],
            Self::Operator => &["operator", "admin", "super"],
            Self::Restore => &["restore", "admin", "super"],
            Self::Admin => &["admin", "super"],
            Self::Super => &["super"],
        }
    }
}

pub fn allowed(role: &str, right: Right) -> bool {
    right.roles().contains(&role)
}

pub struct User {
    pub id: i64,
    pub name: String,
    pub role: String,
    /// "" = lokales Konto, "ad" = Active Directory
    pub source: String,
}

/// Agent oder Rettungssystem.
pub struct Principal {
    pub agent: String,
    pub restore: Option<Restore>,
    /// Das Rettungssystem sichert den Rechner. Der Agent selbst läuft nicht.
    pub rescue: bool,
}

pub struct Restore {
    pub job: i64,
    pub snapshot: String,
    /// Rettungssystem in einer neuen VM.
    pub guest: bool,
}

/// Der Auftrag des Tokens `t` wird noch gebraucht.
pub const ACTIVE_RESTORE: &str = "EXISTS (SELECT 1 FROM jobs WHERE id=t.job_id AND status IN ('queued','waiting','running') AND cancel=0)";

// ---------- Bremse gegen Durchprobieren ----------

pub struct Limiter {
    max: usize,
    window: Duration,
    hits: Mutex<HashMap<String, Vec<Instant>>>,
}

impl Limiter {
    pub fn new(max: usize, window: Duration) -> Self {
        Self { max, window, hits: Mutex::default() }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Vec<Instant>>> {
        self.hits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn blocked(&self, key: &str) -> bool {
        self.recent(key) >= self.max
    }

    fn recent(&self, key: &str) -> usize {
        let mut hits = self.lock();
        let Some(h) = hits.get_mut(key) else { return 0 };
        h.retain(|t| t.elapsed() < self.window);
        let n = h.len();
        if n == 0 {
            hits.remove(key);
        }
        n
    }

    pub fn add(&self, key: String) {
        self.lock().entry(key).or_default().push(Instant::now());
    }

    pub fn allow(&self, key: &str) -> bool {
        let free = self.recent(key) < self.max;
        if free {
            self.add(key.to_owned());
        }
        free
    }

    /// Vergisst Adressen, die sich länger nicht gemeldet haben.
    pub fn sweep(&self) {
        self.lock().retain(|_, h| h.last().is_some_and(|t| t.elapsed() < self.window));
    }
}

// ---------- Personen ----------

const COOKIE: &str = "bastion_session";
const SESSION: i64 = 12 * 3600;

/// Token der Sitzung und ob es im Kopf stand. Den schickt kein Browser von
/// selbst mit, deshalb braucht er keine CSRF-Prüfung.
fn session_token(r: &Req) -> Option<(&str, bool)> {
    match r.header("authorization").strip_prefix("Bearer session:") {
        Some(t) => Some((t, true)),
        None => r.cookie(COOKIE).filter(|t| !t.is_empty()).map(|t| (t, false)),
    }
}

fn set_cookie(mut r: axum::response::Response, value: &str, age: i64) -> Reply {
    let c = format!("{COOKIE}={value}; Path=/; Max-Age={age}; HttpOnly; Secure; SameSite=Strict");
    r.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&c)?);
    Ok(r)
}

impl Server {
    /// Legt beim ersten Start den Administrator an.
    pub fn ensure_admin(&self) -> Result<()> {
        if self.db.count("SELECT COUNT(*) FROM users", [])? > 0 {
            // Bis 0.6.0 durfte jeder Administrator alles
            self.db.exec(
                "UPDATE users SET role='super' WHERE role='admin' AND NOT EXISTS(SELECT 1 FROM users WHERE role='super' AND source='')",
                [],
            )?;
            return Ok(());
        }
        let pw = code::<12>()?;
        let f = self.path(&["initial-admin-password.txt"]);
        crate::state::write_private(&f, format!("Benutzer: admin\nPasswort: {pw}\n").as_bytes())?;
        self.db.exec("INSERT INTO users(name,pw,role,created) VALUES('admin',?,'super',?)", (hash_password(&pw)?, now()))?;
        log!("Erster Administrator angelegt: admin, Passwort in {} (bitte nach der Anmeldung ändern)", f.display());
        Ok(())
    }

    pub fn session_user(&self, r: &Req) -> Result<Option<(User, bool)>> {
        let Some((tok, header)) = session_token(r) else { return Ok(None) };
        let hash = sha(tok);
        let sql =
            "SELECT u.id,u.name,u.role,u.source,s.seen,s.web FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.hash=? AND s.expires>?";
        let row = self.db.row(sql, (&hash, now()), |r| {
            Ok((User { id: r.get(0)?, name: r.get(1)?, role: r.get(2)?, source: r.get(3)? }, r.get::<_, i64>(4)?, r.get::<_, bool>(5)?))
        })?;
        let Some((user, seen, web)) = row else { return Ok(None) };
        // Die Oberfläche fragt ständig nach. Als Tätigkeit zählt nur, was sie
        // nach einer Eingabe kennzeichnet, und jede Änderung.
        let idle = self.db.setting_int("session_idle_minutes", 30) * 60;
        if web && idle > 0 {
            if seen < now() - idle {
                self.db.exec("DELETE FROM sessions WHERE hash=?", [&hash])?;
                return Ok(None);
            }
            if (r.method != Method::GET || r.header("x-bastion-active") == "1") && seen < now() - 15 {
                self.db.exec("UPDATE sessions SET seen=? WHERE hash=?", (now(), &hash))?;
            }
        }
        Ok(Some((user, header)))
    }

    pub fn admin(&self, r: &Req, right: Right) -> Result<User, Fail> {
        let Some((u, header)) = self.session_user(r)? else { return fail(401, "nicht angemeldet") };
        // Diesen Kopf kann eine fremde Seite im Browser nicht mitschicken
        if r.method != Method::GET && !header && r.header("x-bastion") != "1" {
            return fail(403, "CSRF-Prüfung fehlgeschlagen");
        }
        if !allowed(&u.role, right) {
            return fail(403, format!("keine Berechtigung (Rolle {} nötig)", role_name(right.roles()[0]).unwrap_or("?")));
        }
        Ok(u)
    }

    /// Prüft Name und Passwort. Falsche Versuche zählen je Adresse. Ein Konto
    /// wird nie gesperrt, sonst könnte jeder den Besitzer aussperren: Ab 30
    /// Fehlversuchen dauert die Anmeldung nur länger.
    pub fn sign_in(&self, r: &Req, failed: &str) -> Result<User, Fail> {
        #[derive(Deserialize)]
        struct Login {
            #[serde(default)]
            name: String,
            #[serde(default)]
            password: String,
        }
        let l: Login = r.json()?;
        let (ip, account) = (format!("ip:{}", r.client_ip()), format!("user:{}", l.name.to_lowercase()));
        if self.login.blocked(&ip) {
            return fail(429, "zu viele Anmeldeversuche, bitte später erneut versuchen");
        }
        let over = (self.login.recent(&account) + 1).saturating_sub(self.login.max * 3);
        std::thread::sleep(Duration::from_millis(250 * over.min(20) as u64));
        let sql = "SELECT id,pw,role FROM users WHERE name=? AND source=''";
        let row = self.db.row(sql, [&l.name], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?)))?;
        if let Some((id, pw, role)) = row {
            if check_password(&pw, &l.password) {
                return Ok(User { id, name: l.name, role, source: String::new() });
            }
        } else if self.directory_on() {
            match self.directory_login(&l.name, &l.password) {
                Ok(u) => return Ok(u),
                Err(Denied::Password) => {}
                Err(Denied::NoRole) => {
                    self.db.audit(&l.name, failed, &format!("{}: keine Gruppe", r.client_ip()));
                    return fail(403, directory::NO_ROLE);
                }
                // Einzelheiten nur ins Protokoll, noch ist niemand angemeldet
                Err(Denied::Error(e)) => {
                    log!("Anmeldung von {}: {e:#}", l.name);
                    return fail(
                        503,
                        "Active Directory ist gerade nicht erreichbar oder falsch eingerichtet. Lokale Konten funktionieren weiter.",
                    );
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
        self.db.audit(&l.name, failed, &r.client_ip());
        self.login.add(ip);
        self.login.add(account);
        fail(401, directory::WRONG)
    }

    // ---------- Agents ----------

    pub fn agent_auth(&self, r: &Req) -> Result<Principal, Fail> {
        let Some(tok) = r.header("authorization").strip_prefix("Bearer ") else { return fail(401, "keine Anmeldung") };
        if let Some((id, secret)) = tok.strip_prefix("agent:").and_then(|t| t.split_once(':')) {
            let Some(hash) = self.db.get::<Option<String>>("SELECT secret_hash FROM agents WHERE id=?", [id])? else {
                return fail(401, "Agent unbekannt");
            };
            let known = same(hash.unwrap_or_default().as_bytes(), sha(secret).as_bytes());
            // Beim ersten Kontakt löst ein wiederhergestelltes System das Original ab
            let first = || r.method == Method::POST && r.path == "/api/agent/poll";
            if !(known || first() && crate::clones::take_over(self, id, &sha(secret))?) {
                return fail(401, "Agent-Geheimnis falsch");
            }
            return Ok(Principal { agent: id.to_owned(), restore: None, rescue: false });
        }
        if let Some(tok) = tok.strip_prefix("backup:") {
            return self.rescue_backup(tok, r);
        }
        let Some(tok) = tok.strip_prefix("restore:") else { return fail(401, "ungültiges Token") };
        let sql = format!(
            "SELECT t.job_id,t.snapshot_id,t.agent_id,g.job_id IS NOT NULL,{ACTIVE_RESTORE}
             FROM restore_tokens t LEFT JOIN vm_guest g ON g.job_id=t.job_id
             WHERE t.hash=? AND t.expires>? AND (g.job_id IS NULL OR EXISTS
             (SELECT 1 FROM jobs WHERE id=g.job_id AND status='running' AND cancel=0))"
        );
        let row = self.db.row(&sql, (sha(tok), now()), |r| {
            let restore = Restore { job: r.get(0)?, snapshot: r.get(1)?, guest: r.get(3)? };
            Ok((Principal { agent: r.get(2)?, restore: Some(restore), rescue: false }, r.get::<_, bool>(4)?))
        })?;
        let Some((p, active)) = row else { return fail(401, "Wiederherstellungs-Token ungültig oder abgelaufen") };
        // Nach einem Abbruch darf das Rettungssystem noch melden, dass es
        // aufhört, aber nichts mehr lesen.
        if !active && !r.path.starts_with("/api/agent/jobs/") {
            return fail(401, "Die Wiederherstellung wurde beendet oder abgebrochen");
        }
        Ok(p)
    }

    /// Token für genau eine Sicherung. Es darf nur schreiben: Wer sichern darf,
    /// darf noch lange nicht wiederherstellen.
    fn rescue_backup(&self, tok: &str, r: &Req) -> Result<Principal, Fail> {
        let sql = "SELECT t.job_id,t.agent_id,j.status='running' AND j.cancel=0 FROM restore_tokens t JOIN jobs j ON j.id=t.job_id
            WHERE t.hash=? AND t.expires>? AND j.type='backup'";
        let row = self.db.row(sql, (sha(tok), now()), |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get::<_, bool>(2)?)))?;
        let Some((job, agent, active)) = row else { return fail(401, "Token des Backups ungültig oder abgelaufen") };
        let report = r.path.starts_with(&format!("/api/agent/jobs/{job}/"));
        let data = r.path.starts_with("/api/agent/chunks/") || r.path.starts_with("/api/agent/snapshots");
        if r.method == Method::GET || !report && !(data && active) {
            return fail(if data { 401 } else { 403 }, "Das Backup wurde beendet oder darf das nicht");
        }
        Ok(Principal { agent, restore: None, rescue: true })
    }

    pub fn agent_only(&self, r: &Req) -> Result<Principal, Fail> {
        let p = self.agent_auth(r)?;
        if p.restore.is_some() { fail(403, "nicht erlaubt") } else { Ok(p) }
    }

    // ---------- Hinterlegte Zugangsdaten ----------

    fn vault(&self) -> LessSafeKey {
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &self.vault).expect("Schlüssel hat 32 Byte"))
    }

    pub fn seal(&self, plain: &str) -> Result<Vec<u8>> {
        let (nonce, mut b) = (random::<NONCE_LEN>()?, plain.as_bytes().to_vec());
        self.vault().seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut b).ok().context("Verschlüsseln")?;
        Ok([&nonce[..], &b].concat())
    }

    pub fn unseal(&self, b: &[u8]) -> Result<String> {
        let (nonce, data) = b.split_first_chunk::<NONCE_LEN>().context("Daten beschädigt")?;
        let mut data = data.to_vec();
        let p =
            self.vault().open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::empty(), &mut data).ok().context("Daten beschädigt")?;
        Ok(String::from_utf8(p.to_vec())?)
    }
}

pub fn login(s: &App, r: &Req, (): &()) -> Reply {
    let u = s.sign_in(r, "login_failed")?;
    let tok = token()?;
    s.db.exec("DELETE FROM sessions WHERE expires<?", [now()])?;
    s.db.exec("INSERT INTO sessions(hash,user_id,expires,seen,web) VALUES(?,?,?,?,1)", (sha(&tok), u.id, now() + SESSION, now()))?;
    s.db.audit(&u.name, "login", &r.client_ip());
    set_cookie(ok()?, &tok, SESSION)
}

pub fn logout(s: &App, r: &Req, (): &()) -> Reply {
    if let Some(c) = r.cookie(COOKIE) {
        s.db.exec("DELETE FROM sessions WHERE hash=?", [sha(c)])?;
    }
    set_cookie(ok()?, "", 0)
}

pub fn me(s: &App, _: &Req, u: &User) -> Reply {
    json(&json!({"name": u.name, "role": u.role, "version": crate::VERSION, "source": u.source,
        "restore_queue_hours": crate::schedule::RESTORE_QUEUE_HOURS, "delete_approval": s.approval_needed(),
        "approval_waits": s.approval_on() && !s.approval_needed()}))
}

pub fn password(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct Change {
        old: String,
        new: String,
    }
    let c: Change = r.json()?;
    let check = || -> Result<()> {
        ensure!(c.new.chars().count() >= 10, "Das neue Passwort braucht mindestens 10 Zeichen");
        ensure!(u.source.is_empty(), "Das Passwort dieses Kontos wird in Active Directory geändert");
        Ok(())
    };
    check().code(400)?;
    let pw: String = s.db.get("SELECT pw FROM users WHERE id=?", [u.id])?.unwrap_or_default();
    if !check_password(&pw, &c.old) {
        return fail(403, "Altes Passwort falsch");
    }
    s.db.exec("UPDATE users SET pw=? WHERE id=?", (hash_password(&c.new)?, u.id))?;
    // Wer das alte Passwort kannte, ist abgemeldet. Diese Sitzung bleibt.
    let this = session_token(r).map(|t| sha(t.0)).unwrap_or_default();
    s.db.exec("DELETE FROM sessions WHERE user_id=? AND hash<>?", (u.id, this))?;
    let _ = std::fs::remove_file(s.path(&["initial-admin-password.txt"]));
    s.db.audit(&u.name, "password_change", "");
    ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords() {
        let h = hash_password("nur für den Test").unwrap();
        assert!(check_password(&h, "nur für den Test") && !check_password(&h, "falsch") && !check_password("", ""));
        // mit dem Go-Server erzeugt: Passwort "bastion-test"
        assert!(check_password(include_str!("testdata/go-passwort.txt").trim(), "bastion-test"));
    }

    #[test]
    fn limiter_counts_per_key() {
        let l = Limiter::new(2, Duration::from_millis(80));
        assert!(l.allow("a") && l.allow("a") && !l.allow("a") && l.allow("b"));
        std::thread::sleep(Duration::from_millis(100));
        l.sweep();
        assert!(l.lock().is_empty() && l.allow("a"));
    }

    #[test]
    fn rights() {
        assert!(allowed("operator", Right::Files) && !allowed("operator", Right::Restore));
        assert!(allowed("restore", Right::Restore) && !allowed("admin", Right::Super) && !allowed("", Right::Viewer));
    }
}
