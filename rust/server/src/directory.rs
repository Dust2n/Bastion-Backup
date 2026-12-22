//! Active Directory: Anmeldung mit Domänenkonten und Suche nach Rechnern.
//!
//! Der Benutzer meldet sich mit seinem eigenen Passwort am Verzeichnis an,
//! hier wird davon nichts gespeichert. Je Rolle entscheidet eine Gruppe.
//! Lokale Konten gehen vor und funktionieren auch ohne Domänencontroller.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json};
use crate::rollout::Host;
use crate::state::Server;
use crate::trust::Trust;
use anyhow::{Context, Result, anyhow, bail};
use ldap3::adapters::{Adapter, EntriesOnly, PagedResults};
use ldap3::exop::{WhoAmI, WhoAmIResp};
use ldap3::{LdapConn, LdapConnSettings, Scope, SearchEntry, ldap_escape};
use serde::Deserialize;
use serde_json::json;
use std::fmt::Write;
use std::time::Duration;

/// Mächtigste zuerst, für Konten in mehreren Gruppen.
const ROLES: [&str; 5] = ["super", "admin", "operator", "restore", "viewer"];

/// Warum eine Anmeldung nicht gelang.
pub enum Denied {
    Password,
    NoRole,
    Error(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Denied {
    fn from(e: E) -> Self {
        Self::Error(e.into())
    }
}

pub const WRONG: &str = "Benutzername oder Passwort falsch";
pub const NO_ROLE: &str = "Dieses Konto ist in keiner Gruppe, die Bastion verwenden darf";

struct Account {
    name: String,
    sid: String,
    role: Option<&'static str>,
}

/// Ein Konto ohne Passwort gälte dem Verzeichnis als Gast.
fn bind(l: &mut LdapConn, name: &str, password: &str) -> Result<(), Denied> {
    if name.is_empty() || password.is_empty() {
        return Err(Denied::Password);
    }
    let r = l.simple_bind(name, password)?;
    match r.rc {
        0 => Ok(()),
        49 => Err(Denied::Password),
        _ => Err(anyhow!("Anmeldung am Verzeichnis: {r}").into()),
    }
}

fn base(l: &mut LdapConn, given: &str) -> Result<String> {
    if !given.is_empty() {
        return Ok(given.to_owned());
    }
    let root = l.search("", Scope::Base, "(objectClass=*)", vec!["defaultNamingContext"]).and_then(ldap3::SearchResult::success);
    let entry = root.ok().and_then(|r| r.0.into_iter().next()).map(SearchEntry::construct);
    let base = entry.and_then(|e| e.attrs.get("defaultNamingContext")?.first().cloned());
    base.context("Basis-DN nicht ermittelbar, bitte angeben")
}

/// Der angegebene Port gilt für LDAPS.
fn address(server: &str) -> (&str, Option<u16>) {
    let port = server.rsplit_once(':').filter(|p| !p.0.contains(':') || p.0.ends_with(']'));
    match port.and_then(|(h, p)| Some((h, p.parse().ok()?))) {
        Some((h, p)) => (h, Some(p)),
        None => (server, None),
    }
}

fn open(trust: &std::sync::Arc<Trust>, host: &str, port: u16, starttls: bool) -> Result<LdapConn> {
    let set = LdapConnSettings::new().set_conn_timeout(Duration::from_secs(8)).set_config(trust.config()?).set_starttls(starttls);
    let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_owned() };
    let mut l = LdapConn::with_settings(set, &format!("{}://{host}:{port}", if starttls { "ldap" } else { "ldaps" }))?;
    // Gilt jeweils für die nächste Anfrage, deshalb unten noch einmal
    l.with_timeout(Duration::from_secs(15));
    Ok(l)
}

impl Server {
    pub fn directory_on(&self) -> bool {
        !self.db.setting("ad_server", "").is_empty() && !self.db.setting("ad_domain", "").is_empty()
    }

    /// Verbindet mit dem ersten Domänencontroller, der antwortet. Sein
    /// Zertifikat muss vertrauenswürdig sein: Es entscheidet, wer hereindarf.
    /// `ldap_insecure` gilt deshalb nur für die Suche nach Rechnern.
    fn directory(&self) -> Result<LdapConn> {
        let pins = self.db.setting("ldap_fingerprints", "");
        let mut errors = vec![];
        for server in self.db.setting("ad_server", "").split([',', ' ', '\n']).filter(|x| !x.is_empty()) {
            let (trust, (host, port)) = (Trust::new(&pins, false), address(server));
            let mut r = open(&trust, host, port.unwrap_or(636), false);
            if r.is_err() && port.is_none() && trust.seen().is_empty() {
                r = open(&trust, host, 389, true);
            }
            match r {
                Ok(l) => return Ok(l),
                Err(e) if trust.seen().is_empty() => errors.push(format!("{server}: {e:#}")),
                Err(e) => {
                    errors.push(format!("{server}: Zertifikat nicht vertrauenswürdig ({e:#}), SHA-256-Fingerabdruck {}", trust.seen()))
                }
            }
        }
        bail!("Active Directory nicht erreichbar: {}", errors.join("; "))
    }

    fn account(&self, name: &str, password: &str) -> Result<Account, Denied> {
        if name.is_empty() || password.is_empty() {
            return Err(Denied::Password);
        }
        let mut l = self.directory()?;
        let domain = self.db.setting("ad_domain", "");
        let login = if name.contains(['\\', '@']) { name.to_owned() } else { format!("{name}@{domain}") };
        bind(&mut l, &login, password)?;
        // Wer das ist, sagt das Verzeichnis und nicht die Eingabe: Ein Konto
        // einer vertrauten Domäne kann so heißen wie eines von hier
        let who: WhoAmIResp = l.extended(WhoAmI)?.success().context("Konto nicht ermittelbar")?.0.parse();
        let principal = who.authzid.trim_start_matches("u:").to_owned();
        let sam = principal.split_once('\\').map(|p| p.1).filter(|n| !n.is_empty());
        let sam = sam.with_context(|| format!("Konto nicht ermittelbar ({:?})", who.authzid))?;
        let base = base(&mut l, &self.db.setting("ad_base", ""))?;
        let mut find = |filter: &str, attrs: Vec<&str>| -> Result<Vec<SearchEntry>> {
            let found = l.with_timeout(Duration::from_secs(15)).search(&base, Scope::Subtree, filter, attrs)?.success()?.0;
            // Verweise auf andere Domänen sind keine Treffer
            Ok(found.into_iter().filter(|e| !e.is_ref()).map(SearchEntry::construct).collect())
        };
        let filter = format!("(&(objectClass=user)(sAMAccountName={}))", ldap_escape(sam));
        let found = find(&filter, vec!["objectSid", "msDS-PrincipalName"]).context("Suche nach dem Konto")?;
        let [e] = &found[..] else { return Err(Denied::NoRole) };
        if e.attrs.get("msDS-PrincipalName").and_then(|v| v.first()).is_none_or(|p| p.to_lowercase() != principal.to_lowercase()) {
            return Err(Denied::NoRole);
        }
        // Als Text kommt die Kennung, wenn ihre Bytes zufällig einer sind
        let raw = e.bin_attrs.get("objectSid").and_then(|v| v.first().cloned());
        let raw = raw.or_else(|| Some(e.attrs.get("objectSid")?.first()?.clone().into_bytes())).context("Konto ohne SID")?;
        let sid = raw.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        let mut role = None;
        for r in ROLES {
            let group = self.db.setting(&format!("ad_group_{r}"), "");
            if group.is_empty() {
                continue;
            }
            // Die lange Zahl: auch Mitglieder von Gruppen in der Gruppe
            let (g, dn) = (ldap_escape(&*group), ldap_escape(&*e.dn));
            let filter =
                format!("(&(objectClass=group)(|(sAMAccountName={g})(distinguishedName={g}))(member:1.2.840.113556.1.4.1941:={dn}))");
            if !find(&filter, vec!["cn"]).with_context(|| format!("Suche nach der Gruppe {group}"))?.is_empty() {
                role = Some(r);
                break;
            }
        }
        Ok(Account { name: format!("{sam}@{domain}").to_lowercase(), sid, role })
    }

    /// Meldet ein Domänenkonto an. Dazu gibt es eine Zeile bei den Benutzern,
    /// damit Sitzungen, Protokoll und Freigaben wie bei lokalen gehen.
    pub fn directory_login(&self, name: &str, password: &str) -> Result<User, Denied> {
        let a = self.account(name.trim(), password)?;
        let Some(role) = a.role else {
            self.db.exec("DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE source='ad' AND sid=?)", [&a.sid])?;
            self.db.exec("DELETE FROM users WHERE source='ad' AND sid=?", [&a.sid])?;
            return Err(Denied::NoRole);
        };
        let id = match self.db.get("SELECT id FROM users WHERE source='ad' AND sid=?", [&a.sid])? {
            Some(id) => {
                self.db.exec("UPDATE users SET name=?,role=? WHERE id=?", (&a.name, role, id))?;
                id
            }
            None => {
                let sql = "INSERT INTO users(name,pw,role,created,source,sid) VALUES(?,'',?,?,'ad',?)";
                self.db.insert(sql, (&a.name, role, now(), &a.sid)).with_context(|| format!("Konto {} nicht angelegt", a.name))?
            }
        };
        Ok(User { id, name: a.name, role: role.into(), source: "ad".into() })
    }
}

/// Probiert ein Konto mit den gespeicherten Einstellungen.
pub fn test(s: &App, r: &Req, _: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Try {
        name: String,
        password: String,
    }
    let q: Try = r.json()?;
    if !s.directory_on() {
        return fail(400, "Zuerst Domäne und Domänencontroller speichern");
    }
    match s.account(q.name.trim(), &q.password) {
        Ok(Account { name, role: Some(role), .. }) => json(&json!({"name": name, "role": role})),
        Ok(a) => fail(400, format!("{}: Anmeldung gelungen, aber in keiner der eingetragenen Gruppen", a.name)),
        Err(Denied::Password) => fail(400, WRONG),
        Err(Denied::NoRole) => fail(400, NO_ROLE),
        Err(Denied::Error(e)) => fail(400, format!("{e:#}")),
    }
}

/// Rechner der Domäne.
pub fn discover(s: &App, r: &Req, _: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Search {
        server: String,
        base: String,
        cred_id: i64,
        tls: bool,
    }
    let q: Search = r.json()?;
    if q.server.is_empty() {
        return fail(400, "Domänencontroller angeben");
    }
    let c = s.credential(q.cred_id).code(400)?;
    // Hier geht das Passwort eines Domänenkontos hinaus, deshalb nur
    // verschlüsselt und an einen Rechner, dessen Zertifikat stimmt
    let trust = Trust::new(&s.db.setting("ldap_fingerprints", ""), s.db.setting("ldap_insecure", "") == "1");
    let (host, port) = address(&q.server);
    let mut l = match open(&trust, host, port.unwrap_or(if q.tls { 636 } else { 389 }), !q.tls) {
        Ok(l) => l,
        Err(e) if trust.seen().is_empty() => {
            return fail(502, format!("Verschlüsselte Verbindung zu {} nicht möglich: {e:#}. Es wurde kein Passwort gesendet.", q.server));
        }
        Err(e) => {
            let text = format!(
                "Zertifikat von {} ist nicht vertrauenswürdig ({e:#}). SHA-256-Fingerabdruck des vorgelegten Zertifikats: {} – nach Prüfung unter Verwaltung → Benutzer → Active Directory als vertrautes Zertifikat eintragen. Es wurde kein Passwort gesendet.",
                q.server,
                trust.seen()
            );
            return fail(502, text);
        }
    };
    match bind(&mut l, &c.user, &c.secret) {
        Ok(()) => {}
        Err(Denied::Error(e)) => return fail(403, format!("{e:#}")),
        Err(_) => return fail(403, format!("Anmeldung am Verzeichnis: {WRONG}")),
    }
    let mut hosts = computers(&mut l, &q.base).code(502)?;
    hosts.sort_by_key(|h| h.name.to_lowercase());
    s.mark_known(&mut hosts)?;
    json(&hosts)
}

fn computers(l: &mut LdapConn, given: &str) -> Result<Vec<Host>> {
    let base = base(l, given)?;
    // Ohne abgeschaltete Konten
    let filter = "(&(objectCategory=computer)(!(userAccountControl:1.2.840.113556.1.4.803:=2)))";
    let attrs = vec!["dNSHostName", "cn", "operatingSystem", "lastLogonTimestamp"];
    let pages: Vec<Box<dyn Adapter<_, _>>> = vec![Box::new(EntriesOnly::new()), Box::new(PagedResults::new(500))];
    let mut found = l.with_timeout(Duration::from_secs(60)).streaming_search_with(pages, &base, Scope::Subtree, filter, attrs)?;
    let mut out = vec![];
    while let Some(e) = found.next()? {
        let e = SearchEntry::construct(e);
        let get = |k: &str| e.attrs.get(k).and_then(|v| v.first()).cloned().unwrap_or_default();
        let name = Some(get("dNSHostName")).filter(|n| !n.is_empty()).unwrap_or_else(|| get("cn"));
        // Windows zählt in 100 ns seit 1601
        let last = get("lastLogonTimestamp").parse().ok().filter(|t: &i64| *t > 0).map(|t| t / 10_000_000 - 11_644_473_600);
        out.push(Host { name, os: get("operatingSystem"), last_logon: last, ..Host::default() });
    }
    found.result().success().context("Suche")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::address;

    #[test]
    fn addresses() {
        assert_eq!(address("dc01.firma.example"), ("dc01.firma.example", None));
        assert_eq!(address("dc01:3269"), ("dc01", Some(3269)));
        assert_eq!(address("2001:db8::1"), ("2001:db8::1", None));
        assert_eq!(address("[2001:db8::1]:636"), ("[2001:db8::1]", Some(636)));
    }
}
