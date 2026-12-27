//! Prüft Zertifikate anderer Rechner: nach dem Zertifikatsspeicher dieses
//! Servers oder nach einem hinterlegten Fingerabdruck.

use crate::state::lock;
use anyhow::{Context, Result};
use bastion_core::model::Id;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, Error, RootCertStore, SignatureScheme, StreamOwned};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug)]
pub struct Trust {
    pins: Vec<String>,
    /// Jedes Zertifikat annehmen. Nur auf ausdrücklichen Wunsch.
    any: bool,
    system: Option<Arc<WebPkiServerVerifier>>,
    provider: Arc<CryptoProvider>,
    seen: Mutex<String>,
}

/// Der Speicher ändert sich selten und das Lesen dauert.
fn system() -> Option<Arc<WebPkiServerVerifier>> {
    static SYSTEM: OnceLock<Option<Arc<WebPkiServerVerifier>>> = OnceLock::new();
    let load = || {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::new(aws_lc_rs::default_provider())).build().ok()
    };
    SYSTEM.get_or_init(load).clone()
}

impl Trust {
    pub fn new(pins: &str, any: bool) -> Arc<Self> {
        let clean = |p: &str| p.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_lowercase();
        Arc::new(Self {
            pins: pins.split([',', ' ', '\n', '\t', '\r']).map(clean).filter(|p| p.len() == 64).collect(),
            any,
            system: system(),
            provider: Arc::new(aws_lc_rs::default_provider()),
            seen: Mutex::default(),
        })
    }

    /// Fingerabdruck des zuletzt vorgelegten Zertifikats.
    pub fn seen(&self) -> String {
        lock(&self.seen).clone()
    }

    pub fn config(self: &Arc<Self>) -> Result<Arc<ClientConfig>> {
        let c = ClientConfig::builder_with_provider(self.provider.clone()).with_safe_default_protocol_versions()?;
        Ok(Arc::new(c.dangerous().with_custom_certificate_verifier(self.clone()).with_no_client_auth()))
    }
}

impl ServerCertVerifier for Trust {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let print = Id::of(cert).to_string();
        lock(&self.seen).clone_from(&print);
        if self.any || self.pins.contains(&print) {
            return Ok(ServerCertVerified::assertion());
        }
        let system = self.system.as_ref().ok_or_else(|| Error::General("Zertifikatsspeicher des Servers ist leer".into()))?;
        system.verify_server_cert(cert, chain, name, ocsp, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Verbindet mit der ersten Adresse, die antwortet.
pub fn dial(host: &str, port: u16, timeout: Duration) -> Result<TcpStream> {
    let mut last = None;
    for a in (host, port).to_socket_addrs().with_context(|| format!("{host} ist im DNS nicht bekannt"))? {
        match TcpStream::connect_timeout(&a, timeout) {
            Ok(c) => return Ok(c),
            Err(e) => last = Some(e),
        }
    }
    let e = last.map_or_else(|| anyhow::anyhow!("keine Adresse"), Into::into);
    Err(e.context(format!("{host}:{port} nicht erreichbar")))
}

pub type TlsStream = StreamOwned<ClientConnection, TcpStream>;

/// Verschlüsselte Verbindung. Mit `any` gilt jedes Zertifikat, sonst nur eines,
/// dem dieser Server vertraut.
pub fn tls(host: &str, port: u16, timeout: Duration, any: bool) -> Result<TlsStream> {
    let mut tcp = dial(host, port, timeout)?;
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))?;
    let mut c = ClientConnection::new(Trust::new("", any).config()?, ServerName::try_from(host.to_owned())?)?;
    while c.is_handshaking() {
        c.complete_io(&mut tcp)?;
    }
    Ok(StreamOwned::new(c, tcp))
}
