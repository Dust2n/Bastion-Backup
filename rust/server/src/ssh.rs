//! Befehle auf Linux-Rechnern über SSH.

use crate::http::App;
use crate::rollout::Credential;
use crate::trust;
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use russh::ChannelMsg;
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse as Answer};
use russh::keys::PublicKeyOrCertificate as Shown;
use russh::keys::{Algorithm, PrivateKeyWithHashAlg, PublicKey, PublicKeyBase64, decode_secret_key};
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Runtime;

pub struct Ssh {
    rt: Runtime,
    handle: Handle<Host>,
    root: bool,
    /// Passwort für sudo. Bei einem Schlüssel muss sudo ohne gehen.
    sudo: Option<String>,
}

/// Merkt sich beim ersten Mal den Schlüssel des Rechners und besteht danach
/// auf ihm.
struct Host {
    s: App,
    target: String,
}

impl Host {
    fn setting(&self) -> String {
        format!("sshhost:{}", self.target.to_lowercase())
    }
}

impl client::Handler for Host {
    type Error = anyhow::Error;

    async fn check_server_key(&mut self, shown: &Shown) -> Result<bool> {
        // Auch hinter einem Zertifikat zählt der Schlüssel selbst
        let key = match shown {
            Shown::PublicKey { key, .. } => key.clone(),
            Shown::Certificate(c) => PublicKey::from(c.public_key().clone()),
        };
        let (name, got) = (self.setting(), key.public_key_base64());
        let known = self.s.db.setting(&name, "");
        if known.is_empty() {
            self.s.db.set_setting(&name, &got)?;
        } else if known != got {
            bail!(
                "SSH-Hostschlüssel von {} hat sich geändert (möglicher Angriff). Eintrag {name} in den Einstellungen löschen, falls gewollt",
                self.target
            );
        }
        Ok(true)
    }
}

/// Art des bekannten Schlüssels. Ein Rechner hat mehrere, verglichen werden
/// muss derselbe.
fn algorithm(known: &str) -> Option<Algorithm> {
    let b = STANDARD.decode(known).ok()?;
    let n = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
    std::str::from_utf8(b.get(4..4 + n)?).ok()?.parse().ok()
}

pub fn quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
}

impl Ssh {
    pub fn connect(s: &App, target: &str, c: &Credential) -> Result<Self> {
        let tcp = trust::dial(target, 22, Duration::from_secs(15)).context("SSH")?;
        tcp.set_nonblocking(true)?;
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let host = Host { s: s.clone(), target: target.to_owned() };
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(15));
        if let Some(a) = algorithm(&s.db.setting(&host.setting(), "")) {
            let same = |k: &&Algorithm| **k == a || matches!((*k, &a), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }));
            config.preferred.key = Cow::Owned(config.preferred.key.iter().filter(same).cloned().collect());
        }
        let key = c.secret.contains("PRIVATE KEY");
        let sign_in = async {
            let mut h = client::connect_stream(Arc::new(config), tokio::net::TcpStream::from_std(tcp)?, host).await?;
            let good = if key {
                let k = decode_secret_key(&c.secret, None).context("privater Schlüssel")?;
                let hash = h.best_supported_rsa_hash().await?.flatten();
                h.authenticate_publickey(&c.user, PrivateKeyWithHashAlg::new(Arc::new(k), hash)).await?.success()
            } else {
                with_password(&mut h, c).await?
            };
            if !good {
                bail!("Benutzername oder {} falsch", if key { "Schlüssel" } else { "Passwort" });
            }
            anyhow::Ok(h)
        };
        let signed_in = rt.block_on(async { tokio::time::timeout(Duration::from_secs(30), sign_in).await });
        let handle = signed_in.context("SSH: Zeitüberschreitung bei der Anmeldung")?.context("SSH")?;
        Ok(Self { rt, handle, root: c.user == "root", sudo: (!key).then(|| c.secret.clone()) })
    }

    /// Ausgabe und Rückgabewert.
    pub fn run(&self, cmd: &str, stdin: &[u8]) -> Result<(String, u32)> {
        let work = async {
            let mut ch = self.handle.channel_open_session().await?;
            ch.exec(true, cmd).await?;
            // Wer vorher aufhört zu lesen, hat dafür einen Grund. Er steht in der Ausgabe
            let _ = ch.data(stdin).await;
            let _ = ch.eof().await;
            let (mut out, mut code) = (vec![], None);
            while let Some(m) = ch.wait().await {
                match m {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => out.extend_from_slice(&data),
                    ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                    _ => {}
                }
            }
            anyhow::Ok((String::from_utf8_lossy(&out).trim().to_owned(), code.context("Verbindung abgebrochen")?))
        };
        self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(600), work).await }).context("Zeitüberschreitung")?
    }

    pub fn root(&self, cmd: &str) -> Result<(String, u32)> {
        let cmd = quote(cmd);
        match &self.sudo {
            _ if self.root => self.run(&format!("sh -c {cmd}"), b""),
            None => self.run(&format!("sudo -n sh -c {cmd}"), b""),
            Some(p) => self.run(&format!("sudo -S -p '' sh -c {cmd}"), format!("{p}\n").as_bytes()),
        }
    }
}

async fn with_password(h: &mut Handle<Host>, c: &Credential) -> Result<bool> {
    match h.authenticate_password(&c.user, &c.secret).await? {
        AuthResult::Success => return Ok(true),
        AuthResult::Failure { remaining_methods, .. } if !remaining_methods.contains(&russh::MethodKind::KeyboardInteractive) => {
            return Ok(false);
        }
        AuthResult::Failure { .. } => {}
    }
    let mut a = h.authenticate_keyboard_interactive_start(&c.user, None).await?;
    for _ in 0..5 {
        match a {
            Answer::Success => return Ok(true),
            Answer::Failure { .. } => return Ok(false),
            Answer::InfoRequest { prompts, .. } => {
                a = h.authenticate_keyboard_interactive_respond(vec![c.secret.clone(); prompts.len()]).await?;
            }
        }
    }
    Ok(false)
}
