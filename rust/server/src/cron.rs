//! Zeitpläne in der Schreibweise von cron: Minute, Stunde, Tag, Monat, Wochentag.

use anyhow::{Context, Result, bail, ensure};
use jiff::{ToSpan, ZonedDateTime, civil::Time};

/// Erlaubte Werte als Bits.
pub struct Cron {
    minute: u64,
    hour: u64,
    day: u64,
    month: u64,
    weekday: u64,
    /// `*` bei Tag oder Wochentag: Dann müssen beide passen, sonst reicht einer.
    any_day: bool,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn field(text: &str, min: u32, max: u32, names: &[&str], first: u32) -> Result<u64> {
    let value = |s: &str| -> Result<u32> {
        if let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(s)) {
            return Ok(i as u32 + first);
        }
        let n = s.parse().with_context(|| format!("\"{s}\" ist keine Zahl"))?;
        ensure!((min..=max).contains(&n), "{n} liegt nicht zwischen {min} und {max}");
        Ok(n)
    };
    let mut bits = 0;
    for part in text.split(',') {
        let (range, step) = part.split_once('/').map_or((part, None), |(r, s)| (r, Some(s)));
        let (from, to) = match range.split_once('-') {
            _ if range == "*" || range == "?" => (min, max),
            Some((a, b)) => (value(a)?, value(b)?),
            None => (value(range)?, if step.is_some() { max } else { value(range)? }),
        };
        ensure!(from <= to, "\"{part}\": Anfang liegt nach dem Ende");
        let step = step.map_or(Ok(1), str::parse).ok().filter(|s| *s > 0).with_context(|| format!("\"{part}\": Schrittweite ungültig"))?;
        (from..=to).step_by(step).for_each(|n| bits |= 1u64 << n);
    }
    Ok(bits)
}

impl Cron {
    pub fn parse(text: &str) -> Result<Self> {
        let text = match text.trim() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            t => t,
        };
        let f: Vec<_> = text.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = f[..] else { bail!("fünf Angaben nötig, zum Beispiel \"0 22 * * *\"") };
        let star = |s: &str| s.starts_with(['*', '?']);
        Ok(Self {
            minute: field(minute, 0, 59, &[], 0)?,
            hour: field(hour, 0, 23, &[], 0)?,
            day: field(day, 1, 31, &[], 0)?,
            month: field(month, 1, 12, &MONTHS, 1)?,
            weekday: field(weekday, 0, 6, &DAYS, 0)?,
            any_day: star(day) || star(weekday),
        })
    }

    fn day_fits(&self, d: jiff::civil::Date) -> bool {
        let has = |bits: u64, n: i8| (bits >> n) & 1 == 1;
        let (a, b) = (has(self.day, d.day()), has(self.weekday, d.weekday().to_sunday_zero_offset()));
        has(self.month, d.month()) && if self.any_day { a && b } else { a || b }
    }

    /// Der nächste Zeitpunkt nach `t`. Eine Uhrzeit, die es bei der Umstellung
    /// auf Sommerzeit nicht gibt, läuft entsprechend später.
    pub fn next(&self, t: &ZonedDateTime) -> Option<ZonedDateTime> {
        let mut date = t.date();
        // spätestens am 29. Februar des nächsten Schaltjahrs
        for _ in 0..366 * 8 + 1 {
            if self.day_fits(date) {
                for h in (0..24).filter(|h| (self.hour >> h) & 1 == 1) {
                    for m in (0..60).filter(|m| (self.minute >> m) & 1 == 1) {
                        let z = date.to_datetime(Time::constant(h, m, 0, 0)).to_zoned_datetime(t.time_zone().clone()).ok()?;
                        if z > *t {
                            return Some(z);
                        }
                    }
                }
            }
            date = date.checked_add(1.day()).ok()?;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(cron: &str, from: &str) -> String {
        let t: ZonedDateTime = format!("{from}[Europe/Berlin]").parse().unwrap();
        Cron::parse(cron).unwrap().next(&t).map_or("nie".into(), |z| z.strftime("%Y-%m-%d %H:%M").to_string())
    }

    #[test]
    fn next_run() {
        for (cron, from, want) in [
            ("0 22 * * *", "2026-12-22T21:59:59", "2026-12-22 22:00"),
            ("0 22 * * *", "2026-12-22T22:00:00", "2026-12-23 22:00"),
            ("*/15 8-9 * * 1-5", "2026-12-25T09:50:00", "2026-12-28 08:00"),
            ("30 3 1,15 * *", "2026-12-22T00:00:00", "2027-01-01 03:30"),
            // Tag und Wochentag angegeben: einer von beiden reicht
            ("0 6 24 * SUN", "2026-12-22T00:00:00", "2026-12-24 06:00"),
            ("0 6 24 * SUN", "2026-12-24T07:00:00", "2026-12-27 06:00"),
            ("0 0 29 feb *", "2026-12-22T00:00:00", "2028-02-29 00:00"),
            ("0 0 31 2 *", "2026-12-22T00:00:00", "nie"),
            ("@weekly", "2026-12-22T00:00:00", "2026-12-27 00:00"),
            // Umstellung auf Sommerzeit: 02:30 gibt es nicht
            ("30 2 * * *", "2027-03-28T00:00:00", "2027-03-28 03:30"),
        ] {
            assert_eq!(next(cron, from), want, "{cron} ab {from}");
        }
    }

    #[test]
    fn rejects_nonsense() {
        for c in ["", "0 22 * *", "60 0 * * *", "0 24 * * *", "0 0 0 * *", "0 0 * * 7", "a 0 * * *", "5-1 0 * * *", "*/0 0 * * *"] {
            assert!(Cron::parse(c).is_err(), "{c}");
        }
    }
}
