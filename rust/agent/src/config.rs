//! Zugang zum Server, nur für den Administrator lesbar gespeichert.

use crate::client::Client;
use crate::system::{config_path, write_private};
use crate::upload::lock;
use crate::vmware;
use anyhow::{Context, Result};
use bastion_core::model::nullable;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::Mutex;

/// Ein Host ohne eigenen Agent, den dieser unter eigener Kennung betreut.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Remote {
    pub agent_id: String,
    pub secret: String,
    pub name: String,
    pub vmware: vmware::Conn,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Config {
    pub server: String,
    pub fingerprint: String,
    pub agent_id: String,
    pub secret: String,
    /// Schlüssel, mit dem der Server Updates unterschreibt.
    pub signing_key: String,
    /// Betreute VMware-Hosts.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "nullable")]
    pub remotes: Vec<Remote>,
    /// Was eine neuere Version hier abgelegt hat, bleibt erhalten.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Config {
    pub fn load() -> Result<Self> {
        let p = config_path();
        let b = std::fs::read(&p).with_context(|| p.display().to_string())?;
        serde_json::from_slice(&b).with_context(|| p.display().to_string())
    }

    pub fn save(&self) -> Result<()> {
        write_private(&config_path(), &serde_json::to_vec_pretty(self)?)
    }

    /// Ändert die gespeicherten Einstellungen. Mehrere Threads tun das.
    pub fn change(f: impl FnOnce(&mut Self)) -> Result<Self> {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = lock(&ONE);
        let mut c = Self::load()?;
        f(&mut c);
        c.save()?;
        Ok(c)
    }

    pub fn client(&self) -> Result<Client> {
        Client::new(&self.server, &self.fingerprint, format!("agent:{}:{}", self.agent_id, self.secret))
    }
}
