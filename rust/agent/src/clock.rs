//! Uhrzeit für Meldungen. Das Rettungssystem kennt weder seine Zeitzone noch
//! in einer neuen VM die richtige Zeit und zeigt beides wie der Server.

use crate::upload::lock;
use bastion_core::model::Zone;
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use std::sync::Mutex;

struct Clock {
    /// So weit ist die Uhr des Servers voraus.
    ahead: SignedDuration,
    /// Die neueste zuerst.
    zones: Vec<Zone>,
}

static CLOCK: Mutex<Clock> = Mutex::new(Clock { ahead: SignedDuration::ZERO, zones: vec![] });

/// Übernimmt die Zeit des Servers in Sekunden und seine Zeitzone. Eine
/// Exportdatei kennt nur die Zeitzone.
pub fn set(now: Option<i64>, zones: Vec<Zone>) {
    let mut c = lock(&CLOCK);
    if let Some(n) = now.and_then(|n| Timestamp::from_second(n).ok()) {
        c.ahead = n.duration_since(Timestamp::now());
    }
    c.zones = zones;
}

pub fn local(t: Timestamp) -> ZonedDateTime {
    let zone = lock(&CLOCK).zones.iter().find(|z| t.as_second() >= z.from).and_then(|z| Offset::from_seconds(z.offset).ok());
    t.to_zoned_datetime(zone.map_or_else(TimeZone::system, TimeZone::fixed))
}

/// Ohne Server: Die Uhr des Rechners zeigt unter Windows seine Ortszeit. WinPE
/// kennt die Zeitzone nicht und nimmt seine eigene.
pub fn guess(zones: Vec<Zone>) {
    let here = ZonedDateTime::now();
    let real = zones.iter().find(|z| here.timestamp().as_second() >= z.from).map_or(0, |z| z.offset);
    let now = cfg!(windows).then(|| here.timestamp().as_second() + i64::from(here.offset().seconds() - real));
    set(now, zones);
}

/// Richtige Zeit, auch wenn die Uhr dieses Rechners falsch geht.
pub fn utc() -> Timestamp {
    let ahead = lock(&CLOCK).ahead;
    Timestamp::now().checked_add(ahead).unwrap_or_else(|_| Timestamp::now())
}

pub fn now() -> ZonedDateTime {
    local(utc())
}

/// Zeitpunkt einer Sicherung: `22.12.2026 14:05`
pub fn date(time: &str) -> String {
    local(time.parse().unwrap_or_default()).strftime("%d.%m.%Y %H:%M").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_time() {
        let now = Timestamp::now().as_second();
        let (summer, winter) = (1_782_900_000, 1_798_000_000);
        set(Some(now + 3600), vec![Zone { from: 1_792_900_000, offset: 3600 }, Zone { from: 0, offset: 7200 }]);
        let hour = |t| local(Timestamp::from_second(t).unwrap()).offset().seconds();
        assert_eq!((hour(summer), hour(winter)), (7200, 3600));
        assert!((super::now().timestamp().as_second() - now - 3600).abs() < 5);
        set(Some(Timestamp::now().as_second()), vec![]);
    }
}
