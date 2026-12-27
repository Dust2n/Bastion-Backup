//! Auslastung dieses Servers in der letzten Stunde, nur im Speicher.

use crate::auth::User;
use crate::http::{App, Reply, Req, json};
use crate::state::{Server, lock};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::read_to_string;
use std::path::Path;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(15);
const KEPT: usize = 240;

/// Zählerstände. Prozessor und Netz zählen seit dem Start des Rechners.
struct Reading {
    at: Instant,
    cpu: (u64, u64),
    ram: (u64, u64),
    net: (u64, u64),
    disks: HashMap<String, Disk>,
}

/// Zählerstände einer Festplatte seit dem Start des Rechners.
#[derive(Default, Clone, Copy, PartialEq, Debug)]
struct Disk {
    read: u64,
    written: u64,
    /// Fertige Zugriffe.
    accesses: u64,
    /// Millisekunden, in denen sie etwas zu tun hatte.
    busy: u64,
}

/// Beschäftigte und gesamte Zeit. Gastzeit steckt schon in der ersten Spalte.
fn cpu(stat: &str) -> Option<(u64, u64)> {
    let n: Vec<u64> =
        stat.lines().next()?.strip_prefix("cpu ")?.split_whitespace().take(8).map(|v| v.parse().ok()).collect::<Option<_>>()?;
    let total = n.iter().sum();
    Some((total - n.get(3)? - n.get(4).unwrap_or(&0), total))
}

/// Belegt und gesamt. Zwischenspeicher gelten als frei.
fn ram(info: &str) -> Option<(u64, u64)> {
    let value = |key: &str| Some(info.lines().find_map(|l| l.strip_prefix(key))?.split_whitespace().next()?.parse::<u64>().ok()? * 1024);
    let (total, free) = (value("MemTotal:")?, value("MemAvailable:")?);
    Some((total.checked_sub(free)?, total))
}

/// Gesendet und empfangen. Brücken und VLANs zeigen denselben Verkehr noch
/// einmal, sie zählen nur, wenn es keine echte Karte gibt (Container).
fn net(dev: &str, real: impl Fn(&str) -> bool) -> (u64, u64) {
    let cards: Vec<_> = dev
        .lines()
        .filter_map(|l| {
            let (name, rest) = l.split_once(':')?;
            let n: Vec<_> = rest.split_whitespace().map(|v| v.parse().unwrap_or(0)).collect();
            Some((name.trim(), *n.get(8)?, *n.first()?)).filter(|c| c.0 != "lo")
        })
        .collect();
    let any = cards.iter().any(|c| real(c.0));
    cards.iter().filter(|c| !any || real(c.0)).fold((0, 0), |s, c| (s.0 + c.1, s.1 + c.2))
}

/// Nur echte Festplatten: Partitionen und RAID zeigen dieselben Zugriffe noch
/// einmal. Ein Sektor zählt hier immer 512 Bytes.
fn disks(stats: &str, real: impl Fn(&str) -> bool) -> HashMap<String, Disk> {
    let one = |l: &str| {
        let mut words = l.split_whitespace().skip(2);
        let name = words.next().filter(|n| real(n))?.to_owned();
        let n: Vec<u64> = words.map_while(|w| w.parse().ok()).collect();
        let d = Disk { read: n.get(2)? * 512, written: n.get(6)? * 512, accesses: n.first()? + n.get(4)?, busy: *n.get(9)? };
        Some((name, d))
    };
    stats.lines().filter_map(one).collect()
}

fn read() -> Result<Reading> {
    let drive = |name: &str| !name.starts_with("sr") && Path::new("/sys/block").join(name).join("device").exists();
    let card = |name: &str| Path::new("/sys/class/net").join(name).join("device").exists();
    Ok(Reading {
        at: Instant::now(),
        cpu: cpu(&read_to_string("/proc/stat")?).context("/proc/stat nicht lesbar")?,
        ram: ram(&read_to_string("/proc/meminfo")?).context("/proc/meminfo nicht lesbar")?,
        net: net(&read_to_string("/proc/net/dev")?, card),
        // In manchen Containern gibt es die Datei nicht
        disks: disks(&read_to_string("/proc/diskstats").unwrap_or_default(), drive),
    })
}

/// Auslastung zwischen zwei Messungen.
fn between(a: &Reading, b: &Reading) -> Option<Value> {
    let seconds = b.at.duration_since(a.at).as_secs_f64();
    let (busy, total) = (b.cpu.0.checked_sub(a.cpu.0)?, b.cpu.1.checked_sub(a.cpu.1).filter(|t| *t > 0)?);
    // Ein kleinerer Stand heißt: Karte entfernt
    let rate = |a: u64, b: u64| (b.saturating_sub(a) as f64 / seconds) as u64;
    // Eine neue Platte zählt erst ab der nächsten Messung
    let mut sum = Disk::default();
    for (name, d) in &b.disks {
        let old = a.disks.get(name).unwrap_or(d);
        sum.read += d.read.saturating_sub(old.read);
        sum.written += d.written.saturating_sub(old.written);
        sum.accesses += d.accesses.saturating_sub(old.accesses);
        // Die am stärksten beschäftigte bremst, nicht der Durchschnitt
        sum.busy = sum.busy.max(d.busy.saturating_sub(old.busy));
    }
    Some(json!({"at": crate::db::now(), "cpu_percent": (100.0 * busy as f64 / total as f64).min(100.0), "ram_used_bytes": b.ram.0,
        "ram_total_bytes": b.ram.1, "tx_bytes_per_second": rate(a.net.0, b.net.0), "rx_bytes_per_second": rate(a.net.1, b.net.1),
        "disk_read_bytes_per_second": rate(0, sum.read), "disk_write_bytes_per_second": rate(0, sum.written),
        "disk_accesses_per_second": rate(0, sum.accesses), "disk_percent": (sum.busy as f64 / seconds / 10.0).min(100.0)}))
}

/// Misst, bis der Server endet.
pub fn run(s: &Server) -> Result<()> {
    let mut last = read()?;
    // Der erste Wert nach einer Sekunde, damit die Übersicht nicht leer ist
    let mut wait = Duration::from_secs(1);
    while !s.stopping() {
        std::thread::sleep(Duration::from_millis(500));
        if last.at.elapsed() < wait {
            continue;
        }
        wait = EVERY;
        let next = read()?;
        if let Some(v) = between(&last, &next) {
            let mut all = lock(&s.metrics);
            if all.len() == KEPT {
                all.pop_front();
            }
            all.push_back(v);
        }
        last = next;
    }
    Ok(())
}

pub fn show(s: &App, _: &Req, _: &User) -> Reply {
    json(&json!({"samples": *lock(&s.metrics)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_linux() {
        assert_eq!(cpu("cpu  10 1 5 100 20 2 3 4 9 9\ncpu0 1"), Some((25, 145)));
        assert_eq!(cpu("intr 5"), None);
        assert_eq!(ram("MemTotal:  100 kB\nMemFree: 1 kB\nMemAvailable:  40 kB\n"), Some((60 * 1024, 100 * 1024)));
        let dev = "Inter-|  Receive\n face |bytes\n  lo: 9 0 0 0 0 0 0 0 9 0\n eth0: 100 0 0 0 0 0 0 0 7 0\n br0: 50 0 0 0 0 0 0 0 5 0\n";
        assert_eq!(net(dev, |n| n == "eth0"), (7, 100));
        assert_eq!(net(dev, |_| false), (12, 150));
        let stats = "   8  0 sda 10 1 100 5 20 2 200 7 0 1500 12 0 0 0 0 0 0\n   8  1 sda1 9 1 90 5 20 2 200 7 0 1400 12\n";
        let d = Disk { read: 51200, written: 102_400, accesses: 30, busy: 1500 };
        assert_eq!(disks(stats, |n| n == "sda"), [("sda".to_owned(), d)].into());
    }
}
