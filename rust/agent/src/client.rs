//! Verbindung zum Server. Dessen Zertifikat ist über den Fingerabdruck
//! hinterlegt, ohne Fingerabdruck gilt der Zertifikatsspeicher des Rechners.

use crate::upload::lock;
use anyhow::{Context, Result, anyhow, ensure};
use bastion_core::decompress;
use bastion_core::model::{Id, Snapshot};
use reqwest::Method;
use reqwest::blocking::{Body, Response};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::Duration;

/// Antwort des Servers mit einem Fehlercode.
#[derive(Debug)]
pub struct Refused {
    pub status: u16,
    pub text: String,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Server: {} {}", self.status, self.text)
    }
}

impl std::error::Error for Refused {}

/// Fehlercode des Servers, falls er geantwortet hat.
pub fn status(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<Refused>().map(|r| r.status)
}

/// `SHA256:AB:CD…` wird zu `abcd…`.
pub fn clean_fingerprint(f: &str) -> String {
    f.trim().to_lowercase().trim_start_matches("sha256:").replace(':', "")
}

/// So nennt ein vCenter die Zertifikate seiner ESXi-Hosts.
fn sha1(cert: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, cert);
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug)]
struct Pin {
    /// SHA-256 oder SHA-1, zu erkennen an der Länge.
    print: String,
    /// Fingerabdruck des gezeigten Zertifikats.
    seen: Arc<Mutex<String>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let shown = Id::of(cert).to_string();
        lock(&self.seen).clone_from(&shown);
        if shown == self.print || self.print.len() == 40 && sha1(cert) == self.print {
            return Ok(ServerCertVerified::assertion());
        }
        Err(Error::General("Server-Zertifikat passt nicht zum hinterlegten Fingerabdruck".into()))
    }

    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn tls(print: &str, seen: Option<Arc<Mutex<String>>>) -> Result<ClientConfig> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier: Arc<dyn ServerCertVerifier> = if print.is_empty() && seen.is_none() {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .context("Ohne Fingerabdruck braucht der Rechner einen Zertifikatsspeicher")?
    } else {
        Arc::new(Pin { print: print.into(), seen: seen.unwrap_or_default(), provider: provider.clone() })
    };
    let c = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?;
    Ok(c.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth())
}

fn http(tls: ClientConfig) -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .tls_backend_preconfigured(tls)
        .connect_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(16)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(None)
        .build()?)
}

/// Verbindung zu einem Gerät, das genau dieses Zertifikat zeigen muss. In
/// `seen` steht danach das gezeigte, auch wenn es nicht passt.
pub fn pinned(print: &str, seen: Arc<Mutex<String>>) -> Result<reqwest::blocking::Client> {
    http(tls(print, Some(seen))?)
}

const JSON: &str = "application/json";
/// Auch ein großer Block kommt über eine langsame Leitung in dieser Zeit an.
const LONG: Duration = Duration::from_secs(15 * 60);

#[derive(Clone)]
pub struct Client {
    base: String,
    auth: String,
    http: reqwest::blocking::Client,
    /// Der Server nimmt mehrere Blöcke auf einmal an, ab 0.8.0+rc17.
    bundles: Arc<AtomicBool>,
}

impl Client {
    pub fn new(server: &str, fingerprint: &str, auth: String) -> Result<Self> {
        let http = http(tls(&clean_fingerprint(fingerprint), None)?)?;
        Ok(Self { base: server.trim_end_matches('/').into(), auth, http, bundles: Arc::default() })
    }

    pub fn send(&self, method: Method, path: &str, body: Option<(Body, &str)>, timeout: Duration) -> Result<Response> {
        let mut r = self.http.request(method, format!("{}{path}", self.base)).timeout(timeout);
        if !self.auth.is_empty() {
            r = r.bearer_auth(&self.auth);
        }
        if let Some((b, kind)) = body {
            r = r.header("Content-Type", kind).body(b);
        }
        let r = r.send().map_err(readable)?;
        let status = r.status().as_u16();
        if status >= 300 {
            let text: String = r.text().unwrap_or_default().trim().chars().take(4096).collect();
            return Err(Refused { status, text }.into());
        }
        Ok(r)
    }

    /// Schickt `body` und liest die Antwort. `None`: Der Server hat nichts zu sagen.
    pub fn post<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize, timeout: Duration) -> Result<Option<T>> {
        let r = self.send(Method::POST, path, Some((serde_json::to_vec(body)?.into(), JSON)), timeout)?;
        if r.status().as_u16() == 204 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&r.bytes().map_err(readable)?).with_context(|| format!("Antwort auf {path} nicht lesbar"))?))
    }

    pub fn get_json<T: DeserializeOwned>(&self, path: &str, timeout: Duration) -> Result<T> {
        let r = self.send(Method::GET, path, None, timeout)?;
        serde_json::from_slice(&r.bytes().map_err(readable)?).with_context(|| format!("Antwort auf {path} nicht lesbar"))
    }

    /// Schickt `body`, die Antwort ist egal.
    pub fn tell(&self, path: &str, body: &impl Serialize, timeout: Duration) -> Result<()> {
        self.send(Method::POST, path, Some((serde_json::to_vec(body)?.into(), JSON)), timeout).map(drop)
    }
}

/// `reqwest` nennt sonst nur die Adresse und nicht den Grund.
pub fn readable(e: reqwest::Error) -> anyhow::Error {
    let e = e.without_url();
    let mut last: &dyn std::error::Error = &e;
    while let Some(s) = last.source() {
        last = s;
    }
    if e.is_timeout() { anyhow!("Zeit abgelaufen") } else { anyhow!("{last}") }
}

/// Wohin Sicherungen gehen: zum Server oder in eine Exportdatei.
pub trait Store: Send + Sync {
    fn missing(&self, ids: &[Id]) -> Result<Vec<Id>>;
    fn put(&self, id: Id, z: &[u8]) -> Result<()>;
    /// Speichert mehrere verdichtete Blöcke, zusammen höchstens 16 MiB.
    fn put_all(&self, blocks: &[(Id, Vec<u8>)]) -> Result<()> {
        blocks.iter().try_for_each(|(id, z)| self.put(*id, z))
    }
    fn get(&self, id: &Id) -> Result<Vec<u8>>;
    fn snapshot(&self, id: &str) -> Result<Snapshot>;
    fn finish(&self, s: &Snapshot) -> Result<()>;
}

impl Store for Client {
    fn missing(&self, ids: &[Id]) -> Result<Vec<Id>> {
        #[derive(serde::Deserialize)]
        struct Reply {
            #[serde(deserialize_with = "bastion_core::model::nullable")]
            missing: Vec<Id>,
            #[serde(default)]
            bundles: bool,
        }
        let r: Option<Reply> = self.post("/api/agent/chunks/missing", &serde_json::json!({"ids": ids}), LONG)?;
        let r = r.context("leere Antwort")?;
        self.bundles.store(r.bundles, Relaxed);
        Ok(r.missing)
    }

    fn put(&self, id: Id, z: &[u8]) -> Result<()> {
        self.send(Method::PUT, &format!("/api/agent/chunks/{id}"), Some((z.to_vec().into(), "application/zstd")), LONG).map(drop)
    }

    /// Einzeln verschickt, kostet jeder kleine Block einen Weg hin und zurück.
    fn put_all(&self, blocks: &[(Id, Vec<u8>)]) -> Result<()> {
        if blocks.len() < 2 || !self.bundles.load(Relaxed) {
            return blocks.iter().try_for_each(|(id, z)| self.put(*id, z));
        }
        let mut b = Vec::with_capacity(blocks.iter().map(|(_, z)| z.len() + 36).sum());
        for (id, z) in blocks {
            b.extend_from_slice(&id.0);
            b.extend_from_slice(&u32::try_from(z.len())?.to_le_bytes());
            b.extend_from_slice(z);
        }
        self.send(Method::POST, "/api/agent/chunks/bundle", Some((b.into(), "application/octet-stream")), LONG).map(drop)
    }

    fn get(&self, id: &Id) -> Result<Vec<u8>> {
        let once = || -> Result<Vec<u8>> {
            let z = self.send(Method::GET, &format!("/api/agent/chunks/{id}"), None, LONG)?.bytes().map_err(readable)?;
            let b = decompress(&z)?;
            ensure!(Id::of(&b) == *id, "Datenblock {id}: Prüfsumme falsch");
            Ok(b)
        };
        let mut n = 0;
        loop {
            match once() {
                Err(e) if n < 3 && status(&e) != Some(404) => n += 1,
                r => return r,
            }
            sleep(Duration::from_secs(2 * n));
        }
    }

    fn snapshot(&self, id: &str) -> Result<Snapshot> {
        self.get_json(&format!("/api/agent/snapshots/{id}"), LONG)
    }

    fn finish(&self, s: &Snapshot) -> Result<()> {
        self.tell("/api/agent/snapshots", s, LONG)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_by_length() {
        let pin = |print: &str| Pin { print: print.into(), seen: Arc::default(), provider: Arc::new(aws_lc_rs::default_provider()) };
        let fits = |print: &str| {
            let name = ServerName::try_from("esx01").unwrap();
            pin(print).verify_server_cert(&CertificateDer::from(b"abc".to_vec()), &[], &name, &[], UnixTime::now()).is_ok()
        };
        assert!(fits("a9993e364706816aba3e25717850c26c9cd0d89d"));
        assert!(fits("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        for wrong in ["", "a9993e364706816aba3e25717850c26c9cd0d89e", "ba7816bf8f01cfea414140de5dae2223b00361a3"] {
            assert!(!fits(wrong), "{wrong}");
        }
    }
}
