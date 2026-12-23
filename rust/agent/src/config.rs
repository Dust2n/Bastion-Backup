//! Zugang zum Server, nur für den Administrator lesbar gespeichert.

use crate::client::Client;
use crate::system::{config_path, write_private};
use anyhow::{Context, Result};
use bastion_core::model::nullable;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
    pub remotes: Vec<Value>,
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

    pub fn client(&self) -> Result<Client> {
        Client::new(&self.server, &self.fingerprint, format!("agent:{}:{}", self.agent_id, self.secret))
    }
}
