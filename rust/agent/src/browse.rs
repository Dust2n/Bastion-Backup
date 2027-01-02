//! Zeigt dem Server, was in einem Ordner liegt, für die Auswahl im Plan und
//! beim Import aus Acronis, und für die Diagnosedaten das eigene Protokoll.

use crate::client::Client;
use crate::report::Log;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Mehr zeigt die Oberfläche nicht.
const MAX: usize = 2000;

#[derive(Deserialize)]
pub struct Request {
    token: String,
    #[serde(default)]
    path: String,
    /// Anmeldung an der Freigabe, leer: mit den Rechten des Agents.
    #[serde(default)]
    share_user: String,
    #[serde(default)]
    share_password: String,
    /// Statt eines Ordners das Ende des eigenen Protokolls.
    #[serde(default)]
    log: bool,
}

#[derive(Serialize)]
struct Entry {
    name: String,
    path: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    dir: bool,
    #[serde(skip_serializing_if = "bastion_core::model::zero")]
    size: u64,
}

#[derive(Serialize, Default)]
struct Reply {
    path: String,
    parent: String,
    entries: Vec<Entry>,
    total: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    log: Option<String>,
}

pub fn answer(c: &Client, log: &Log, r: &Request) {
    let reply = if r.log { Reply { log: Some(log.tail(1 << 20)), ..Reply::default() } } else { open(r) };
    if let Err(e) = c.tell(&format!("/api/agent/list/{}", r.token), &reply, Duration::from_secs(30)) {
        log.line(&format!("Antwort an den Server: {e:#}"));
    }
}

#[cfg(windows)]
fn open(r: &Request) -> Reply {
    use bastion_windows::net;
    let _login = match net::share_of(&r.path) {
        Some(s) if !r.share_user.is_empty() => match net::connect(&s, &r.share_user, &r.share_password) {
            Ok(l) => Some(l),
            Err(e) => return Reply { error: format!("Anmeldung an {s}: {e}"), ..Reply::default() },
        },
        _ => None,
    };
    list(&r.path)
}

#[cfg(not(windows))]
fn open(r: &Request) -> Reply {
    if !r.share_user.is_empty() || !r.share_password.is_empty() {
        return Reply { error: "Freigaben mit Anmeldung öffnet nur ein Windows-System".into(), ..Reply::default() };
    }
    list(&r.path)
}

/// Der Pfad ohne `..`.
fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => _ = out.pop(),
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(windows)]
fn drives() -> Reply {
    let one = |c: char| Entry { name: format!("{c}:\\"), path: format!("{c}:\\"), dir: true, size: 0 };
    let entries: Vec<_> = bastion_windows::system::drives().into_iter().map(one).collect();
    Reply { total: entries.len(), entries, ..Reply::default() }
}

fn list(path: &str) -> Reply {
    #[cfg(windows)]
    if path.is_empty() {
        return drives();
    }
    // `D:` allein wäre dort der gerade offene Ordner
    let drive = cfg!(windows) && path.len() == 2 && path.ends_with(':');
    let path = PathBuf::from(if drive {
        format!("{path}\\")
    } else if path.is_empty() {
        "/".into()
    } else {
        path.to_owned()
    });
    if !path.is_absolute() {
        return Reply { error: "Bitte einen vollständigen Pfad angeben".into(), ..Reply::default() };
    }
    let path = clean(&path);
    let mut out = Reply {
        path: path.display().to_string(),
        parent: path.parent().map(|p| p.display().to_string()).unwrap_or_default(),
        ..Reply::default()
    };
    match read(&path) {
        Ok(mut all) => {
            all.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
            out.total = all.len();
            all.truncate(MAX);
            for e in all.iter_mut().filter(|e| !e.dir) {
                e.size = fs::symlink_metadata(&e.path).ok().filter(fs::Metadata::is_file).map_or(0, |m| m.len());
            }
            out.entries = all;
        }
        Err(e) => {
            out.error = match e.kind() {
                ErrorKind::NotFound => format!("{} gibt es auf diesem System nicht", out.path),
                ErrorKind::PermissionDenied => format!("Kein Zugriff auf {}", out.path),
                _ => e.to_string(),
            }
        }
    }
    out
}

fn read(path: &Path) -> io::Result<Vec<Entry>> {
    let mut out = vec![];
    for e in fs::read_dir(path)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        // gehört nie in eine Sicherung
        if path == Path::new("/") && ["proc", "sys", "dev", "run"].contains(&&*name) {
            continue;
        }
        if cfg!(windows) && ["system volume information", "$recycle.bin"].contains(&&*name.to_lowercase()) {
            continue;
        }
        out.push(Entry { path: path.join(&name).display().to_string(), name, dir: e.file_type()?.is_dir(), size: 0 });
    }
    Ok(out)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn folder() {
        let r = list("/etc/../etc/./");
        assert_eq!((&*r.path, &*r.parent, &*r.error), ("/etc", "/", ""));
        assert!(r.entries.iter().any(|e| e.name == "passwd" && e.size > 0));
        assert!(!list("").entries.iter().any(|e| e.name == "proc"));
        assert!(list("/gibt/es/nicht").error.contains("gibt es auf diesem System nicht"));
        assert!(!list("etc").error.is_empty());
    }
}
