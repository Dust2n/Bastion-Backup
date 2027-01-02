//! Uhr für Sperrfristen und Freigaben. Sie hängt am Zähler des Kernels und
//! nicht an der Uhrzeit: Wer diese von Hand oder über einen Zeitserver
//! verstellt, hebt damit keine Sperre auf.
//!
//! Sie zählt Sekunden wie die Uhrzeit und stimmt mit ihr überein, solange
//! niemand die Uhr verstellt.

use crate::db::{Db, now};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;

const KEY: &str = "lock_clock";
/// So viel zählt höchstens, während der Rechner aus war. Ob seine Uhr danach
/// stimmt, lässt sich nicht prüfen. Dauerte es länger, enden Sperren später.
const AWAY: i64 = 86400;

/// Der letzte bekannte Stand.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct Saved {
    /// Kennung des Systemstarts und Sekunden seitdem.
    boot: String,
    up: f64,
    /// Stand dieser Uhr, 0: noch keiner.
    at: f64,
    /// Um so viel ging die Uhrzeit vor.
    ahead: i64,
}

impl Saved {
    /// Stand dieser Uhr beim Start des Dienstes.
    fn resume(&self, boot: &str, up: f64, wall: i64) -> f64 {
        let expected = (wall - self.ahead) as f64;
        if self.at <= 0.0 {
            expected
        } else if !boot.is_empty() && self.boot == boot && up >= self.up {
            self.at + (up - self.up)
        } else {
            expected.clamp(self.at, self.at + AWAY as f64)
        }
    }
}

pub struct LockClock {
    boot: String,
    up: f64,
    at: f64,
}

/// Sekunden seit dem Start des Rechners, auch im Ruhezustand gezählt. Ohne
/// Angabe bleibt die Uhr stehen, und Sperren bleiben bestehen.
fn uptime() -> f64 {
    let text = fs::read_to_string("/proc/uptime").unwrap_or_default();
    text.split(' ').next().and_then(|x| x.parse().ok()).unwrap_or(0.0)
}

impl LockClock {
    pub fn open(db: &Db) -> Result<Self> {
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim().to_owned();
        let saved: Saved = match db.setting(KEY, "") {
            x if x.is_empty() => Saved::default(),
            x => serde_json::from_str(&x)?,
        };
        let up = uptime();
        let c = Self { at: saved.resume(&boot, up, now()), boot, up };
        c.save(db)?;
        Ok(c)
    }

    fn at(&self, up: f64) -> f64 {
        self.at + (up - self.up).max(0.0)
    }

    pub fn now(&self) -> i64 {
        self.at(uptime()) as i64
    }

    /// Um so viel geht die Uhrzeit dieser Uhr vor.
    pub fn ahead(&self) -> i64 {
        match now() - self.now() {
            // Rundung und das Nachstellen durch den Zeitserver
            d if d.abs() <= 2 => 0,
            d => d,
        }
    }

    pub fn save(&self, db: &Db) -> Result<()> {
        let up = uptime();
        let s = Saved { boot: self.boot.clone(), up, at: self.at(up), ahead: self.ahead() };
        Ok(db.set_setting(KEY, &serde_json::to_string(&s)?)?)
    }
}

/// Nach dem Einspielen eines Server-Backups liegt der gespeicherte Stand
/// beliebig weit zurück. Das darf nur, wer am Server selbst angemeldet ist.
pub fn restored(db: &Db) -> Result<()> {
    let old: Saved = serde_json::from_str(&db.setting(KEY, "{}")).unwrap_or_default();
    Ok(db.set_setting(KEY, &serde_json::to_string(&Saved { ahead: old.ahead, ..Saved::default() })?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86400;

    #[test]
    fn ignores_the_wall_clock() {
        let t = 1_800_000_000;
        let s = Saved { boot: "a".into(), up: 100.0, at: t as f64, ahead: 0 };
        // Neustart des Dienstes: Nur der Zähler gilt, gleich was die Uhr sagt
        for wall in [t - 7 * DAY, t, t + 400 * DAY] {
            assert_eq!(s.resume("a", 160.0, wall) as i64, t + 60);
        }
        // Neustart des Rechners: nie zurück, höchstens einen Tag vor
        for (wall, want) in [(t - 7 * DAY, t), (t + 3600, t + 3600), (t + 400 * DAY, t + DAY)] {
            assert_eq!(s.resume("b", 5.0, wall) as i64, want);
        }
        // Ein Container zählt nach seinem Neustart von vorn, mit derselben Kennung
        assert_eq!(s.resume("a", 5.0, t + 3600) as i64, t + 3600);
        // Was die Uhr vorher schon vorging, zählt auch nach dem Neustart nicht
        let s = Saved { ahead: 7 * DAY, ..s };
        assert_eq!(s.resume("b", 5.0, t + 7 * DAY + 60) as i64, t + 60);
        // Zum ersten Mal und nach dem Einspielen eines Server-Backups
        assert_eq!(Saved::default().resume("a", 5.0, t) as i64, t);
        assert_eq!(Saved { ahead: 60, ..Saved::default() }.resume("a", 5.0, t) as i64, t - 60);
    }

    #[test]
    fn survives_restarts() {
        let dir = std::env::temp_dir().join(format!("bastion-lockclock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("x.db")).unwrap();
        let c = LockClock::open(&db).unwrap();
        assert!((c.now() - now()).abs() <= 2 && c.ahead() == 0);
        // Die Uhr ging beim letzten Mal eine Woche vor
        let s = Saved { boot: c.boot.clone(), up: uptime(), at: (now() - 7 * DAY) as f64, ahead: 7 * DAY };
        db.set_setting(KEY, &serde_json::to_string(&s).unwrap()).unwrap();
        let c = LockClock::open(&db).unwrap();
        assert!((c.ahead() - 7 * DAY).abs() <= 2);
        restored(&db).unwrap();
        assert!((LockClock::open(&db).unwrap().ahead() - 7 * DAY).abs() <= 2);
        fs::remove_dir_all(&dir).unwrap();
    }
}
