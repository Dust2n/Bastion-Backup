//! Fortschritt, Protokoll und Ergebnis eines Auftrags.

use crate::clock;
use crate::system::private;
use crate::upload::{Cancel, lock};
use bastion_core::model::zero;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Serialize, Default, Clone)]
pub struct Progress {
    pub percent: f64,
    pub files: i64,
    pub bytes: i64,
    pub total: i64,
    #[serde(skip_serializing_if = "zero")]
    pub message: String,
    #[serde(skip_serializing_if = "zero")]
    pub log: Vec<String>,
    /// Sagt dem Server, dass dieser Agent `Wish` versteht.
    pub control: bool,
}

/// Was der Server auf den Stand eines Auftrags antwortet.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Wish {
    pub cancel: bool,
    paused: bool,
    /// KiB/s, wenn jemand die Bandbreite geändert hat.
    limit: Option<i64>,
}

impl Progress {
    pub fn set(&mut self, files: i64, bytes: i64, total: i64) {
        (self.files, self.bytes, self.total) = (files, bytes, total);
        if total > 0 {
            self.percent = (bytes as f64 * 100.0 / total as f64).min(99.0);
        }
    }
}

#[derive(Serialize, Default)]
pub struct Outcome {
    pub success: bool,
    pub message: String,
    #[serde(skip_serializing_if = "zero")]
    pub snapshot_id: String,
    #[serde(skip_serializing_if = "zero")]
    pub log: Vec<String>,
    /// Es geht nach einem Neustart weiter.
    #[serde(skip_serializing_if = "zero")]
    pub waiting: bool,
    /// Gesichert, aber ein Dienst war nicht bereit. Ein neuer Versuch lohnt sich.
    #[serde(skip_serializing_if = "zero")]
    pub again: bool,
    /// VMs, die nicht mehr auf diesem Host sind.
    #[serde(skip_serializing_if = "zero")]
    pub missing: Vec<String>,
    /// Nachweis einer Wiederherstellung.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<Value>,
    /// Was der Agent beim Verbinden mit einem VMware-Host erfahren hat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vmware: Option<Value>,
    /// Was die Suche nach Archiven von Acronis gefunden hat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<Value>,
}

impl Outcome {
    pub fn ok(message: impl Into<String>) -> Self {
        Self { success: true, message: message.into(), ..Self::default() }
    }
}

/// Protokoll des Agents: Datei bis 10 MB und auf Wunsch der Bildschirm.
#[derive(Clone)]
pub struct Log(Arc<Mutex<Out>>);

type Show = Box<dyn Fn(&str) + Send>;

struct Out {
    file: Option<(PathBuf, File)>,
    show: Option<Show>,
}

fn dated(text: &str) -> String {
    format!("{} {text}\n", clock::now().strftime("%Y/%m/%d %H:%M:%S"))
}

const MAX_LOG: u64 = 10 << 20;

fn append(p: &Path) -> Option<File> {
    private(OpenOptions::new().create(true).append(true)).open(p).ok()
}

impl Log {
    pub fn new(file: Option<&Path>, screen: bool) -> Self {
        let file = file.and_then(|p| Some((p.to_owned(), append(p)?)));
        let show = screen.then(|| Box::new(|t: &str| eprint!("{}", dated(t))) as Show);
        Self(Arc::new(Mutex::new(Out { file, show })))
    }

    /// Jede Zeile geht nur an `show`.
    pub fn to(show: impl Fn(&str) + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Out { file: None, show: Some(Box::new(show)) })))
    }

    pub fn line(&self, text: &str) {
        let mut o = lock(&self.0);
        if let Some(show) = &o.show {
            show(text);
        }
        let Some((path, f)) = &mut o.file else { return };
        if f.metadata().is_ok_and(|m| m.len() > MAX_LOG) {
            let _ = fs::rename(&path, format!("{}.1", path.display()));
            if let Some(new) = append(path) {
                *f = new;
            }
        }
        let _ = f.write_all(dated(text).as_bytes());
    }

    /// Die letzten ganzen Zeilen, zusammen höchstens `max` Bytes, auch aus der
    /// vorigen Datei.
    pub fn tail(&self, max: usize) -> String {
        let Some(path) = lock(&self.0).file.as_ref().map(|f| f.0.clone()) else { return String::new() };
        let mut all = vec![];
        for p in [format!("{}.1", path.display()).into(), path] {
            all.extend(fs::read(p).unwrap_or_default());
        }
        let mut end = &all[all.len().saturating_sub(max)..];
        if end.len() < all.len() {
            end = end.iter().position(|b| *b == b'\n').map_or(end, |i| &end[i + 1..]);
        }
        String::from_utf8_lossy(end).into_owned()
    }
}

#[derive(Default)]
struct State {
    progress: Progress,
    fresh: Vec<String>,
    lines: usize,
}

/// Was der Auftrag gerade tut. Der Server fragt es alle paar Sekunden ab.
pub struct Report {
    pub job: i64,
    pub cancel: Cancel,
    log: Log,
    state: Mutex<State>,
}

impl Report {
    pub fn new(job: i64, log: Log) -> Self {
        Self { job, cancel: Cancel::default(), log, state: Mutex::default() }
    }

    pub fn log(&self, text: impl AsRef<str>) {
        let line = format!("{} {}", clock::now().strftime("%H:%M:%S"), text.as_ref());
        self.log.line(&line);
        let mut s = lock(&self.state);
        if s.lines < 1000 {
            s.lines += 1;
            s.fresh.push(line);
        }
    }

    pub fn update(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut lock(&self.state).progress);
    }

    /// Pausiert und bremst, wie der Server es möchte.
    pub fn obey(&self, w: &Wish) {
        self.cancel.limit(w.limit);
        if self.cancel.pause(w.paused) {
            self.log(if w.paused { "Pausiert" } else { "Fortgesetzt" });
        }
    }

    /// Bricht ab, wenn der Server es möchte.
    pub fn obey_cancel(&self, w: &Wish) {
        if w.cancel && !self.cancel.is_set() {
            self.log("Abbruch durch Administrator");
            self.cancel.set();
        }
    }

    /// Ein weiterer Auftrag mit demselben Protokoll.
    pub fn next(&self, job: i64) -> Self {
        Self::new(job, self.log.clone())
    }

    /// Stand, ohne dass Zeilen für den Server verloren gehen.
    pub fn peek(&self) -> Progress {
        let s = lock(&self.state);
        Progress { log: vec![], ..s.progress.clone() }
    }

    /// Stand mit den Zeilen, die der Server noch nicht kennt.
    pub fn take(&self) -> Progress {
        let mut s = lock(&self.state);
        Progress { log: std::mem::take(&mut s.fresh), control: true, ..s.progress.clone() }
    }
}

/// Zeile ins Protokoll eines Auftrags.
#[macro_export]
macro_rules! say {
    ($rep:expr, $($a:tt)*) => { $rep.log(format!($($a)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_of_log() {
        let dir = std::env::temp_dir().join(format!("bastion-log-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("agent.log");
        fs::write(dir.join("agent.log.1"), "alt eins\nalt zwei\n").unwrap();
        fs::write(&file, "neu drei\n").unwrap();
        let log = Log::new(Some(&file), false);
        assert_eq!(log.tail(100), "alt eins\nalt zwei\nneu drei\n");
        assert_eq!(log.tail(20), "alt zwei\nneu drei\n");
        assert_eq!(Log::new(None, false).tail(20), "");
        fs::remove_dir_all(&dir).unwrap();
    }
}
