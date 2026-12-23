//! Sichern, Prüfen und Zurückspielen mit Exportdateien, ohne Server.

use crate::backup::{self, Params};
use crate::client::{Refused, Store};
use crate::report::{Log, Report};
use crate::restore::{self, Existing, Rights, Target};
use crate::system::{self, canonical, private};
use crate::upload::{Cancel, lock};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::bundle::{Reader, Writer};
use bastion_core::human;
use bastion_core::model::{Id, Info, Snapshot};
use crossbeam_channel::bounded;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

/// Nimmt Blöcke an wie der Server und schreibt sie in die Datei.
struct Bundle {
    /// `None`, sobald die Datei abgeschlossen ist.
    w: RwLock<Option<Writer<File>>>,
    done: Mutex<Option<File>>,
}

impl Bundle {
    fn with<T>(&self, f: impl FnOnce(&Writer<File>) -> Result<T>) -> Result<T> {
        let w = self.w.read().ok().context("abgebrochen")?;
        // Eine volle oder abgezogene Platte: Wiederholen hilft nicht
        f(w.as_ref().context("Exportdatei ist schon abgeschlossen")?).map_err(|e| Refused { status: 507, text: format!("{e:#}") }.into())
    }
}

impl Store for Bundle {
    fn missing(&self, ids: &[Id]) -> Result<Vec<Id>> {
        self.with(|w| Ok(ids.iter().copied().filter(|id| w.claim(*id)).collect()))
    }

    fn put(&self, id: Id, z: &[u8]) -> Result<()> {
        self.with(|w| w.put_compressed(id, z))
    }

    fn get(&self, id: &Id) -> Result<Vec<u8>> {
        bail!("Datenblock {id} lässt sich beim Schreiben nicht lesen")
    }

    fn snapshot(&self, _: &str) -> Result<Snapshot> {
        bail!("ohne Server gibt es keine vorige Sicherung")
    }

    fn finish(&self, s: &Snapshot) -> Result<()> {
        let w = self.w.write().ok().and_then(|mut w| w.take()).context("abgebrochen")?;
        *lock(&self.done) = Some(w.finish(s)?);
        Ok(())
    }
}

/// Sichert das ganze System oder nur `paths` in eine neue Datei in `to`.
pub fn backup(to: &Path, paths: Vec<String>, pass: &str) -> Result<PathBuf> {
    let to = canonical(to).with_context(|| format!("Zielordner {} ist nicht vorhanden", to.display()))?;
    let absolute = |p: String| Ok(std::path::absolute(p)?.to_string_lossy().into_owned());
    let paths = paths.into_iter().map(absolute).collect::<Result<Vec<_>>>()?;
    let kind = if paths.is_empty() { "image" } else { "files" };
    let mut p = Params { kind: kind.into(), paths, use_snapshot: true, ..Params::default() };
    let snap = backup::describe("", &p)?;
    let info = Info::of(&snap);
    let file = to.join(info.file_name());
    let part = PathBuf::from(format!("{}.teil", file.display()));
    // Sonst sicherte sich die Datei selbst
    p.excludes.push(part.to_string_lossy().replace(['[', '*', '?'], "?"));
    let f = private(OpenOptions::new().write(true).create_new(true)).open(&part).with_context(|| part.display().to_string())?;
    let r = store(f, pass, &info, &p, snap).and_then(|()| Ok(fs::rename(&part, &file)?));
    if r.is_err() {
        let _ = fs::remove_file(&part);
    }
    r.map(|()| file)
}

fn store(f: File, pass: &str, info: &Info, p: &Params, snap: Snapshot) -> Result<()> {
    let b = Arc::new(Bundle { w: RwLock::new(Some(Writer::new(f, pass, info)?)), done: Mutex::default() });
    let rep = Report::new(0, Log::new(None, true));
    let out = thread::scope(|s| {
        let (stop, stopped) = bounded::<()>(0);
        let rep = &rep;
        s.spawn(move || {
            let mut last = 0;
            while stopped.recv_timeout(Duration::from_secs(3)).is_err_and(|e| e.is_timeout()) {
                let p = rep.take();
                if p.percent as i64 != last {
                    last = p.percent as i64;
                    println!("  {last:3} %  {} gelesen, {} Dateien", human(p.bytes), p.files);
                }
            }
        });
        let r = backup::run(b.clone(), rep, p, snap, &|_, _| Ok(()));
        drop(stop);
        r
    })?;
    println!("{}", out.message);
    lock(&b.done).take().context("Exportdatei nicht abgeschlossen")?.sync_all().context("Exportdatei schreiben")
}

pub fn check(file: &str, pass: &str) -> Result<String> {
    let r = Reader::open(file, pass)?;
    r.verify()?;
    let i = Info::of(&r.snapshot);
    Ok(format!("{} vom {} ({})", i.name(), i.local_time().strftime("%d.%m.%Y %H:%M"), human(i.bytes)))
}

/// Spielt eine Datei in einen Ordner zurück. Mehrere Volumes bekommen
/// eigene Unterordner.
pub fn restore(file: &str, to: &Path, full: bool, pass: &str) -> Result<()> {
    system::keep_modes();
    let r = Reader::open(file, pass)?;
    let mut bad = 0;
    for (i, v) in r.snapshot.volumes.iter().enumerate() {
        ensure!(v.fs == "hyperv" || v.win_stream == cfg!(windows), "Die Sicherung stammt von einem anderen Betriebssystem");
        let to = if r.snapshot.volumes.len() == 1 { to.to_owned() } else { to.join((i + 1).to_string()) };
        let rights = match (v.fs == "hyperv", full) {
            (true, _) => Rights::Plain,
            (_, true) => Rights::Full,
            _ => Rights::Restricted,
        };
        let mut t = Target::new(&to, rights, Existing::Replace)?;
        let st = restore::volume(&|id| r.get(id), v, &mut t, &[], &Cancel::default(), &mut |_| ())?;
        st.named.iter().for_each(|e| eprintln!("Fehler: {e}"));
        println!("{} nach {}: {} Dateien, {}, {} Fehler", v.key, to.display(), st.files, human(st.bytes), st.errors);
        #[cfg(windows)]
        if t.reboot {
            println!("Benutzte Dateien werden beim nächsten Neustart ersetzt");
        }
        bad += st.errors;
    }
    ensure!(bad == 0, "{bad} Einträge nicht wiederhergestellt");
    Ok(())
}
