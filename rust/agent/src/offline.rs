//! Sichern, Prüfen und Zurückspielen mit Exportdateien, ohne Server.

use crate::backup::{self, Params};
use crate::client::{Refused, Store};
use crate::report::{Log, Outcome, Report};
use crate::restore::{self, Existing, Rights, Target};
use crate::system::{self, canonical, private};
use crate::upload::{Cancel, lock};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::bundle::{Reader, Writer};
use bastion_core::human;
use bastion_core::model::{Id, Info, Snapshot};
use crossbeam_channel::bounded;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

/// Nimmt Blöcke an wie der Server und schreibt sie in die Datei.
struct Bundle {
    /// `None`, sobald die Datei abgeschlossen ist.
    w: RwLock<Option<Writer<Out>>>,
    done: Mutex<Option<Out>>,
}

/// Schreibt regelmäßig alles auf die Platte. Sonst liegen viele GB im
/// Arbeitsspeicher, und das Backup steht am Ende minutenlang bei 99 %.
#[derive(Debug)]
struct Steady {
    file: File,
    open: usize,
}

const SYNC: usize = 256 << 20;

impl Write for Steady {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(b)?;
        self.open += n;
        if self.open >= SYNC {
            self.open = 0;
            self.file.sync_data()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Auf USB-Platten schreibt Windows jeden Aufruf sofort weg. Kleine Stücke
/// bremsen dort auf wenige MB/s.
type Out = BufWriter<Steady>;
const BUFFER: usize = 16 << 20;

impl Bundle {
    fn with<T>(&self, f: impl FnOnce(&Writer<Out>) -> Result<T>) -> Result<T> {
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
        bail!("ohne Server gibt es kein voriges Backup")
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
    // Sonst sicherte sich die Datei selbst
    p.excludes.push(unfinished(&to.join(info.file_name())).to_string_lossy().replace(['[', '*', '?'], "?"));
    write(&to, pass, &info, |b| show(b, &p, snap)).map(|(file, _)| file)
}

fn unfinished(file: &Path) -> PathBuf {
    format!("{}.teil", file.display()).into()
}

/// Schreibt eine neue Datei in den Ordner `to`. Was hineinkommt, sichert `f`.
pub fn write(to: &Path, pass: &str, info: &Info, f: impl FnOnce(Arc<dyn Store>) -> Result<Outcome>) -> Result<(PathBuf, Outcome)> {
    let file = to.join(info.file_name());
    ensure!(!file.exists(), "{} gibt es schon", file.display());
    let part = unfinished(&file);
    let new = private(OpenOptions::new().write(true).create_new(true)).open(&part).with_context(|| part.display().to_string())?;
    let r = Writer::new(BufWriter::with_capacity(BUFFER, Steady { file: new, open: 0 }), pass, info).and_then(|w| {
        let b = Arc::new(Bundle { w: RwLock::new(Some(w)), done: Mutex::default() });
        let out = f(b.clone())?;
        let end = lock(&b.done).take().context("Exportdatei nicht abgeschlossen")?;
        end.into_inner()?.file.sync_all().context("Exportdatei schreiben")?;
        fs::rename(&part, &file)?;
        Ok(out)
    });
    if r.is_err() {
        let _ = fs::remove_file(&part);
    }
    r.map(|out| (file, out))
}

/// Sichert und zeigt den Stand auf der Konsole.
fn show(b: Arc<dyn Store>, p: &Params, snap: Snapshot) -> Result<Outcome> {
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
        let r = backup::run(b, rep, p, snap, &|_, _| Ok(()));
        drop(stop);
        r
    })?;
    println!("{}", out.message);
    Ok(out)
}

pub fn check(file: &str, pass: &str) -> Result<String> {
    let r = Reader::open(file, pass)?;
    r.verify(|_| ())?;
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
        ensure!(v.fs == "hyperv" || v.win_stream == cfg!(windows), "Das Backup stammt von einem anderen Betriebssystem");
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
