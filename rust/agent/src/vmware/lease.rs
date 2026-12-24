//! Platten holen oder bringen: Der Host öffnet dafür Adressen, solange er
//! regelmäßig hört, dass die Übertragung noch läuft.

use super::soap::{Node, Obj, Session};
use super::text;
use crate::upload::Cancel;
use anyhow::{Context, Result, bail};
use crossbeam_channel::{RecvTimeoutError, Sender, bounded};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread;
use std::time::Duration;

pub struct Lease {
    s: Arc<Session>,
    lease: Obj,
    /// Übertragene Byte.
    pub moved: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    _alive: Sender<()>,
}

impl Lease {
    pub fn new(s: Arc<Session>, lease: Obj) -> Self {
        let (alive, stopped) = bounded(0);
        let (moved, total) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(1)));
        let (s1, lease1, moved1, total1) = (s.clone(), lease.clone(), moved.clone(), total.clone());
        // Ohne Lebenszeichen beendet der Host die Übertragung nach einigen Minuten
        thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_secs(10)) {
                let pct = (moved1.load(Relaxed) * 100 / total1.load(Relaxed)).min(99);
                let _ = s1.call(&lease1, "HttpNfcLeaseProgress", &format!("<percent>{pct}</percent>"));
            }
        });
        Self { s, lease, moved, total, _alive: alive }
    }

    /// Wartet auf die Adressen.
    pub fn ready(&self, cancel: &Cancel) -> Result<Node> {
        loop {
            let mut p = self.s.props(&self.lease, &["state", "info", "error"])?;
            match text(&p, "state") {
                "ready" => {
                    let info = p.remove("info").context("keine Angaben des Hosts")?;
                    self.total.store((info.num("totalDiskCapacityInKB") as u64 * 1024).max(1), Relaxed);
                    return Ok(info);
                }
                "error" => bail!("{}", p.get("error").map_or("", |e| e.text("localizedMessage"))),
                _ => cancel.sleep(Duration::from_millis(500))?,
            }
        }
    }

    pub fn complete(&self) -> Result<()> {
        self.s.call(&self.lease, "HttpNfcLeaseComplete", "").map(drop)
    }

    pub fn abort(&self) {
        let _ = self.s.call(&self.lease, "HttpNfcLeaseAbort", "");
    }
}

pub fn disks(info: &Node) -> Vec<&Node> {
    let is_disk = |d: &&Node| d.text("disk") == "true" || d.text("url").ends_with(".vmdk");
    info.all("deviceUrl").filter(is_disk).collect()
}

/// Der Host nennt sich selbst „*“.
pub fn url(s: &Session, disk: &Node) -> String {
    disk.text("url").replacen("https://*", &s.url(""), 1)
}

/// Controller, Bus und Platz einer Platte.
pub fn unit_of(disk: &Node) -> Option<(&str, usize, usize)> {
    unit(disk.text("importKey")).or_else(|| unit(disk.text("key")))
}

/// Sie stehen am Ende des Schlüssels, `/vm-2/VirtualLsiLogicSASController0:1`.
fn unit(key: &str) -> Option<(&str, usize, usize)> {
    let (a, b) = key.rsplit_once(':')?;
    let digits = a.len() - a.bytes().rev().take_while(u8::is_ascii_digit).count();
    let class = a[..digits].rsplit('/').next().unwrap_or_default();
    Some((class, a[digits..].parse().ok()?, b.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places() {
        assert_eq!(unit("/vm-2/VirtualLsiLogicSASController0:12"), Some(("VirtualLsiLogicSASController", 0, 12)));
        assert_eq!(unit("disk-0"), None);
    }
}
