//! Eigenes Zertifikat für den Browser.
//!
//! Es gilt nur für den dafür eingetragenen Namen. Agents und Rettungsmedien
//! erkennen den Server an seinem ersten Zertifikat, das bleibt für alle
//! anderen Namen und für Verbindungen ohne Namen.

use crate::auth::User;
use crate::http::{App, Code, Reply, Req, fail, json};
use crate::state::{Server, lock};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bastion_core::model::Id;
use p12_keystore::{KeyStore, KeyStoreEntry, Pkcs12ImportPolicy};
use rustls::crypto::aws_lc_rs::sign::any_supported_type;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::{ClientHello, ParsedCertificate, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use x509_parser::prelude::*;

const KEY: &str = "web_cert_sealed";

#[derive(Debug)]
struct Web {
    host: String,
    key: Arc<CertifiedKey>,
}

#[derive(Debug)]
pub struct Certificates {
    own: Arc<CertifiedKey>,
    web: RwLock<Option<Web>>,
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let web = self.web.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let hit = web.as_ref().filter(|w| hello.server_name().is_some_and(|n| n.eq_ignore_ascii_case(&w.host)));
        Some(hit.map_or(&self.own, |w| &w.key).clone())
    }
}

impl Certificates {
    pub fn new(own: CertifiedKey) -> Self {
        Self { own: Arc::new(own), web: RwLock::default() }
    }

    fn set(&self, web: Option<Web>) {
        *self.web.write().unwrap_or_else(std::sync::PoisonError::into_inner) = web;
    }

    fn info(&self) -> Result<Value> {
        self.web.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().map_or(Ok(json!({})), Web::info)
    }
}

pub fn certified(chain: Vec<CertificateDer<'static>>, key: &PrivateKeyDer<'_>) -> Result<CertifiedKey> {
    let key = CertifiedKey::new(chain, any_supported_type(key).context("Nicht unterstützter privater Schlüssel")?);
    key.keys_match()?;
    Ok(key)
}

impl Web {
    fn new(host: &str, chain: &[Vec<u8>], key: &[u8]) -> Result<Self> {
        let chain = chain.iter().cloned().map(CertificateDer::from).collect();
        Ok(Self { host: host.to_owned(), key: Arc::new(certified(chain, &PrivatePkcs8KeyDer::from(key).into())?) })
    }

    fn info(&self) -> Result<Value> {
        let der = &self.key.cert[0];
        let (_, c) = X509Certificate::from_der(der)?;
        let names: Vec<_> = c.subject_alternative_name()?.into_iter().flat_map(|n| &n.value.general_names).collect();
        let names: Vec<_> = names.into_iter().filter_map(|n| if let GeneralName::DNSName(n) = n { Some(*n) } else { None }).collect();
        Ok(json!({"host": self.host, "issuer": c.issuer().to_string(), "names": names, "expires": c.validity().not_after.timestamp(),
            "fingerprint": Id::of(der).to_string(), "intermediates": self.key.cert.len() - 1}))
    }
}

fn valid_host(host: &str) -> bool {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    host.len() <= 253 && host.contains('.') && host.parse::<IpAddr>().is_err() && host.split('.').all(label)
}

/// Prüft eine PFX-Datei und liefert Kette und Schlüssel daraus.
fn parse(host: &str, pfx: &[u8], password: &str) -> Result<(Vec<Vec<u8>>, Vec<u8>)> {
    ensure!(valid_host(host), "Vollständigen DNS-Namen ohne Protokoll und Port eingeben");
    let store = KeyStore::from_pkcs12(pfx, password, Pkcs12ImportPolicy::Relaxed).ok();
    let found = store.as_ref().and_then(|s| Some(s.private_key_chain()?.1));
    let found = found.context("PFX konnte nicht geöffnet werden. Passwort, Dateiformat und enthaltenen privaten Schlüssel prüfen.")?;
    let others =
        store.iter().flat_map(KeyStore::entries).filter_map(|e| if let KeyStoreEntry::Certificate(c) = e.1 { Some(c) } else { None });
    let ders: Vec<&[u8]> = found.certs().iter().chain(others).map(p12_keystore::Certificate::as_der).collect();
    let all = ders.iter().map(|d| Ok(X509Certificate::from_der(d)?.1)).collect::<Result<Vec<_>>>().context("Zertifikat nicht lesbar")?;

    let signer =
        any_supported_type(&PrivatePkcs8KeyDer::from(found.key().as_der()).into()).context("Nicht unterstützter privater Schlüssel")?;
    let public = signer.public_key().context("Nicht unterstützter privater Schlüssel")?;
    let leaf = all.iter().find(|c| !c.is_ca() && c.public_key().raw == &*public);
    let leaf = leaf.context("Kein passendes Serverzertifikat zum privaten Schlüssel gefunden")?;
    let der = CertificateDer::from(leaf.as_raw());
    let named = ParsedCertificate::try_from(&der).and_then(|c| {
        rustls::client::verify_server_name(&c, &ServerName::try_from(host).map_err(|e| rustls::Error::General(e.to_string()))?)
    });
    ensure!(named.is_ok(), "Der DNS-Name ist im Zertifikat nicht als alternativer Name (SAN) enthalten");
    ensure!(leaf.validity().is_valid(), "Das Serverzertifikat ist abgelaufen oder noch nicht gültig");
    ensure!(leaf.key_usage()?.is_none_or(|u| u.value.digital_signature()), "Das Zertifikat erlaubt keine digitale Signatur");
    let server = leaf.extended_key_usage()?.is_none_or(|u| u.value.any || u.value.server_auth);
    ensure!(server, "Das Zertifikat ist nicht für Serverauthentifizierung ausgestellt");

    // Windows legt oft auch die Stammstelle und fremde Zertifikate dazu.
    // Gesendet wird nur die geordnete Kette bis unter die Stammstelle.
    let (mut chain, mut at) = (vec![], Some(leaf));
    while let Some(c) = at {
        if !chain.is_empty() && c.verify_signature(Some(c.public_key())).is_ok() {
            break;
        }
        ensure!(!chain.iter().any(|x: &Vec<u8>| x == c.as_raw()), "Zyklische Zertifikatskette");
        ensure!(c.validity().is_valid(), "Zwischenzertifikat außerhalb des Gültigkeitszeitraums");
        chain.push(c.as_raw().to_vec());
        at = all
            .iter()
            .find(|p| p.is_ca() && c.issuer().as_raw() == p.subject().as_raw() && c.verify_signature(Some(p.public_key())).is_ok());
    }
    Ok((chain, found.key().as_der().to_vec()))
}

fn pem(kind: &str, der: &[u8]) -> String {
    let text = STANDARD.encode(der);
    let lines: Vec<_> = text.as_bytes().chunks(64).map(String::from_utf8_lossy).collect();
    format!("-----BEGIN {kind}-----\n{}\n-----END {kind}-----\n", lines.join("\n"))
}

impl Server {
    /// Host der Adresse, unter der sich Agents melden. Dafür bleibt das erste
    /// Zertifikat zuständig.
    fn is_agent_host(&self, host: &str) -> bool {
        let url = self.public_url();
        let rest = url.split_once("://").map_or(&*url, |p| p.1);
        let end =
            if rest.starts_with('[') { rest.find(']').map_or(rest.len(), |i| i + 1) } else { rest.find([':', '/']).unwrap_or(rest.len()) };
        rest[..end].trim_end_matches('.').eq_ignore_ascii_case(host)
    }

    pub fn load_web_certificate(&self) -> Result<()> {
        use rustls::pki_types::pem::PemObject;
        let raw = self.db.setting(KEY, "");
        if raw.is_empty() {
            return Ok(());
        }
        let plain = self.unseal(&STANDARD.decode(raw)?)?;
        let (host, bundle) = plain.split_once('\n').context("ungültiger Webservername")?;
        ensure!(!self.is_agent_host(host), "ungültiger Webservername");
        let chain = CertificateDer::pem_slice_iter(bundle.as_bytes()).collect::<Result<Vec<_>, _>>()?;
        let key = certified(chain, &PrivateKeyDer::from_pem_slice(bundle.as_bytes())?)?;
        self.certificates.set(Some(Web { host: host.to_owned(), key: Arc::new(key) }));
        Ok(())
    }
}

pub fn show(s: &App, _: &Req, _: &User) -> Reply {
    json(&s.certificates.info()?)
}

pub fn save(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct New {
        host: String,
        password: String,
        pfx: String,
        preview: bool,
    }
    if !r.tls {
        return fail(400, "Import nur über den HTTPS-Port von Bastion möglich");
    }
    let bad = "Ungültige Anfrage oder PFX größer als 1 MiB";
    let Ok(q) = r.json::<New>() else { return fail(400, bad) };
    let Some(pfx) = STANDARD.decode(&q.pfx).ok().filter(|p| p.len() <= 1 << 20) else { return fail(400, bad) };
    let host = q.host.trim().to_lowercase();
    let (chain, key) = parse(&host, &pfx, &q.password).code(400)?;
    let web = Web::new(&host, &chain, &key).code(400)?;
    if s.is_agent_host(&host) {
        return fail(400, "Einen anderen DNS-Namen als die Agent-Adresse verwenden");
    }
    let info = web.info()?;
    if !q.preview {
        let bundle: String = chain.iter().map(|c| pem("CERTIFICATE", c)).collect::<String>() + &pem("PRIVATE KEY", &key);
        let _one = lock(&s.enqueue);
        s.db.set_setting(KEY, &STANDARD.encode(s.seal(&format!("{host}\n{bundle}"))?))?;
        s.certificates.set(Some(web));
        s.db.audit(&u.name, "web_certificate", &format!("{host} {}", info["fingerprint"].as_str().unwrap_or("")));
    }
    json(&info)
}

pub fn delete(s: &App, _: &Req, u: &User) -> Reply {
    let _one = lock(&s.enqueue);
    s.db.set_setting(KEY, "")?;
    s.certificates.set(None);
    s.db.audit(&u.name, "web_certificate", "entfernt");
    json(&json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert!(valid_host("backup.firma.example"));
        for h in ["backup", "192.0.2.1", "https://a.b", "a.b:8443", "-a.b", "a..b", "A.b", ""] {
            assert!(!valid_host(h), "{h}");
        }
    }
}
