//! ESXi-Hosts, die der Server selbst betreut: ohne Agent dazwischen und im
//! selben Programm.

use crate::agent::{self, Agent};
use crate::config::{Config, Remote};
use crate::report::Log;
use crate::vmware::VMware;
use anyhow::Result;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub use crate::vmware::{Conn, Unconfirmed};

/// Wie der Server zu erreichen ist.
pub struct Server {
    /// Von diesem Rechner aus.
    pub url: String,
    /// Von einer VM auf dem Host aus.
    pub guests: String,
    pub fingerprint: String,
}

/// Meldet sich an und nennt das gezeigte Zertifikat und das Produkt.
pub fn probe(conn: &Conn) -> (String, Result<String>) {
    let host = VMware::new(conn.clone());
    let about = host.about();
    (host.seen(), about)
}

/// Betreut den Host in einem eigenen Thread, bis `stop` gesetzt ist.
pub fn serve(
    server: Server,
    id: &str,
    secret: &str,
    name: &str,
    conn: Conn,
    stop: Arc<AtomicBool>,
    log: impl Fn(&str) + Send + 'static,
) -> Result<()> {
    let cfg = Config { server: server.url, fingerprint: server.fingerprint, ..Config::default() };
    let r = Remote { agent_id: id.into(), secret: secret.into(), name: name.into(), vmware: conn };
    let agent = Agent::for_host(&cfg, server.guests, r, Log::to(log))?;
    std::thread::spawn(move || agent.poll(&stop));
    Ok(())
}

/// Bricht laufende Aufträge ab und wartet kurz, bis sie aufgeräumt haben.
pub fn stop() {
    agent::stop();
}
