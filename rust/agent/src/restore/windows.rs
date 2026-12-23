//! Schreibt in einen Ordner von Windows, samt Rechten, weiteren Strömen und
//! kurzen Namen.
//!
//! Ein gefälschter Pfad darf nicht aus dem Ziel herausführen. Deshalb fragt
//! der Agent bei jedem Ordner nach, wo er wirklich liegt, und hält ihn offen,
//! solange er darin schreibt: So lange lässt er sich nicht umbenennen.

use super::{Content, Existing, Out, Rights, Sink, below, other_name, plain};
use crate::system::attribute::{COMPRESSED, NORMAL, READ_ONLY, SETTABLE, SPARSE};
use crate::system::verbatim;
use anyhow::{Context, Result, ensure};
use bastion_core::model::{Kind, Node};
use bastion_windows::file::{
    self, ATTRIBUTES, AUDIT, BACKUP, BackupWriter, EXISTING, Info, LIST, NO_FOLLOW, READ, REMOVE, REPLACE, SECURITY, SET_ATTRIBUTES,
    SHARE_ALL, SHARE_KEEP, SHARE_READ, WRITE,
};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

const DENIED: i32 = 5;
const IN_USE: i32 = 32;
/// Ein laufendes Programm.
const MAPPED: i32 = 1224;

pub struct Target {
    root: PathBuf,
    /// Wo das Ziel wirklich liegt. Verknüpfungen auf dem Weg dorthin hat der
    /// Administrator angelegt.
    real: String,
    /// `real` beginnt mit dem Gerät. Nicht jedes Dateisystem kennt es.
    volume: bool,
    rights: Rights,
    existing: Existing,
    /// Der gerade offene Ordner.
    parent: Option<(String, File)>,
    /// Ordner, deren Zeiten noch zu setzen sind.
    dirs: Vec<(String, Info)>,
    /// Zeiten der Ordner erhalten, in die nachträglich etwas kommt.
    late: bool,
    /// Eine benutzte Datei wird erst beim Neustart ersetzt.
    pub reboot: bool,
}

/// Öffnet einen Ordner durch alle Verknüpfungen hindurch und sagt, wo er liegt.
fn real(p: &Path, volume: bool) -> io::Result<(File, String)> {
    let open = |access, share| file::open(p, access, share, EXISTING, BACKUP);
    let f = open(LIST | ATTRIBUTES, SHARE_KEEP).or_else(|e| {
        // Ein anderes Programm will ihn gerade umbenennen
        if e.raw_os_error() == Some(IN_USE) { open(ATTRIBUTES, SHARE_ALL) } else { Err(e) }
    })?;
    let path = file::real_path(&f, volume)?;
    Ok((f, path.trim_end_matches('\\').to_lowercase()))
}

fn info(n: &Node) -> Info {
    let a = n.mode & SETTABLE;
    let attributes = if a == 0 && n.kind != Kind::Dir { NORMAL } else { a };
    Info { attributes, created: n.btime, read: n.atime, written: n.mtime, changed: n.ctime, ..Info::default() }
}

fn set_dir(p: &Path, i: &Info) {
    let f = file::open(p, SET_ATTRIBUTES, SHARE_ALL, EXISTING, BACKUP | NO_FOLLOW);
    let _ = f.and_then(|f| file::set_info(&f, i));
}

fn writable(p: &Path, share: u32, how: u32) -> io::Result<File> {
    let with = |access| file::open(p, access, share, how, BACKUP | NO_FOLLOW);
    // Ohne das Recht dafür bleibt die Überwachungsliste weg
    with(READ | WRITE | REMOVE | SECURITY).or_else(|_| with(READ | WRITE | REMOVE | (SECURITY & !AUDIT)))
}

fn make_dir(p: &Path) -> io::Result<()> {
    match fs::create_dir(p) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

struct Stream<'a>(BackupWriter<'a>);

impl Content for Stream<'_> {
    fn write_all(&mut self, b: &[u8]) -> Result<()> {
        Ok(self.0.write_all(b)?)
    }
}

/// Auf Volumes ohne Komprimierung bleibt der Eintrag, wie er ist.
fn compress(f: &File, n: &Node) {
    let want = n.mode & COMPRESSED != 0;
    if file::info(f).is_ok_and(|i| (i.attributes & COMPRESSED != 0) != want) {
        let _ = file::set_compressed(f, want);
    }
}

type Fill<'a> = &'a mut dyn FnMut(&mut dyn Content) -> Result<()>;

fn stream(f: &File, content: Fill) -> Result<()> {
    let mut s = Stream(BackupWriter::new(f));
    content(&mut s)?;
    Ok(s.0.finish()?)
}

impl Target {
    pub fn new(root: &Path, rights: Rights, existing: Existing) -> Result<Self> {
        bastion_windows::system::enable_privileges();
        let what = || format!("Zielordner {}", root.display());
        fs::create_dir_all(root).with_context(what)?;
        let root = verbatim(root).join("");
        let open = |volume| real(&root, volume).map(|(_, p)| (p, volume));
        let (path, volume) = open(true).or_else(|_| open(false)).with_context(what)?;
        Ok(Self { root, real: path, volume, rights, existing, parent: None, dirs: vec![], late: false, reboot: false })
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel.replace('/', "\\"))
    }

    /// Öffnet einen Ordner im Ziel, wenn er wirklich dort liegt.
    fn dir(&self, rel: &str) -> Result<File> {
        let (f, got) = real(&self.path(rel), self.volume)?;
        let want = if rel.is_empty() { self.real.clone() } else { format!("{}\\{}", self.real, rel.replace('/', "\\").to_lowercase()) };
        ensure!(got == want, "{rel} führt über eine Verknüpfung aus dem Zielordner heraus");
        Ok(f)
    }

    /// Geht in den Ordner `rel`. Fehlende entstehen neu: Bei einer Auswahl
    /// nennt der Baum die Ordner darüber nicht.
    fn enter(&mut self, rel: &str) -> Result<()> {
        if self.parent.as_ref().is_some_and(|(p, _)| p == rel) {
            return Ok(());
        }
        let missing = |e: &anyhow::Error| e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == ErrorKind::NotFound);
        let f = match self.dir(rel) {
            Err(e) if !rel.is_empty() && missing(&e) => {
                let (up, name) = rel.rsplit_once('/').unwrap_or(("", rel));
                ensure!(plain(name), "unzulässiger Pfad im Backup, übersprungen");
                self.enter(up)?;
                make_dir(&self.path(rel))?;
                self.dir(rel)
            }
            r => r,
        }?;
        if self.late && !rel.is_empty() {
            self.dirs.push((rel.into(), Info { attributes: 0, ..file::info(&f)? }));
        }
        self.parent = Some((rel.into(), f));
        Ok(())
    }

    /// Setzt die Zeiten der Ordner, in denen `next` nicht mehr liegt.
    fn leave(&mut self, next: Option<&str>) {
        while let Some((rel, i)) = self.dirs.last().filter(|(rel, _)| next.is_none_or(|n| n != *rel && !below(n, rel))) {
            set_dir(&self.path(rel), i);
            self.dirs.pop();
        }
    }

    fn folder(&mut self, n: &Node, content: Fill) -> Result<()> {
        let p = self.path(&n.path);
        if !n.path.is_empty() {
            make_dir(&p)?;
        }
        if n.stream_size > 0 || n.inline.is_some() {
            self.parent = None; // der Inhalt kann eine Verknüpfung daraus machen
            let f = writable(&p, SHARE_ALL, EXISTING)?;
            stream(&f, content)?;
            compress(&f, n);
        }
        self.dirs.push((n.path.clone(), info(n)));
        Ok(())
    }

    fn file(&mut self, n: &Node, name: &str, content: Fill) -> Result<()> {
        let parent = n.split().0;
        let folder = self.path(parent);
        let there = fs::symlink_metadata(folder.join(name)).ok();
        let to = match self.existing {
            Existing::Keep if there.is_some() => return Ok(()),
            Existing::Rename if there.is_some() => folder.join(other_name(name)),
            _ => folder.join(name),
        };
        // erst vollständig schreiben, dann an die richtige Stelle
        let tmp = folder.join(".bastion-tmp"); // `name` kann schon so lang sein wie erlaubt
        let _ = fs::remove_file(&tmp);
        let r = (|| {
            if self.rights == Rights::Plain {
                let f = File::create(&tmp)?;
                self.dir(parent)?;
                let mut out = Out { sparse: file::set_sparse(&f).is_ok(), f };
                content(&mut out)?;
                let f = out.finish()?;
                file::set_info(&f, &Info { attributes: 0, ..info(n) })?;
                drop(f);
                return Ok(fs::rename(&tmp, &to)?);
            }
            let f = writable(&tmp, SHARE_READ, REPLACE)?;
            // Ein leerer Ordner kann zur Verknüpfung werden, obwohl er offen
            // ist. Jetzt enthält er etwas
            self.dir(parent)?;
            if n.mode & SPARSE != 0 {
                file::set_sparse(&f)?;
            }
            compress(&f, n);
            stream(&f, content)?;
            if there.is_some_and(|m| m.file_attributes() & READ_ONLY != 0) {
                file::set_info(
                    &file::open(&to, SET_ATTRIBUTES, SHARE_ALL, EXISTING, BACKUP | NO_FOLLOW)?,
                    &Info { attributes: NORMAL, ..Info::default() },
                )?;
            }
            match file::rename(&f, &to) {
                Err(e) if self.rights == Rights::Full && matches!(e.raw_os_error(), Some(DENIED | IN_USE | MAPPED)) => {
                    let new = (0..).map(|i| folder.join(format!("bastion-neu-{i}.tmp"))).find(|p| !p.exists()).context("kein Name frei")?;
                    file::rename(&f, &new)?;
                    file::set_info(&f, &info(n))?;
                    file::replace_at_reboot(&new, &to).context("in Benutzung, Ersetzen beim Neustart nicht möglich")?;
                    self.reboot = true;
                    return Ok(());
                }
                r => r?,
            }
            if !n.short.is_empty() {
                let _ = file::set_short_name(&f, &n.short); // nicht jedes Volume führt kurze Namen
            }
            Ok(file::set_info(&f, &info(n))?)
        })();
        if r.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        r
    }
}

impl Sink for Target {
    fn late(&mut self) {
        self.leave(None);
        self.late = true;
    }

    fn finish(&mut self) {
        self.parent = None;
        self.leave(None);
    }

    fn write(&mut self, n: &Node, content: Fill) -> Result<()> {
        if !self.late {
            self.leave(Some(&n.path));
        }
        if n.path.is_empty() {
            return if self.rights == Rights::Full && n.kind == Kind::Dir { self.folder(n, content) } else { Ok(()) };
        }
        let (parent, name) = n.split();
        ensure!(plain(name) && !n.path.starts_with('/'), "unzulässiger Pfad im Backup, übersprungen");
        ensure!(self.rights != Rights::Plain || matches!(n.kind, Kind::Dir | Kind::File), "wird hier nicht unterstützt");
        self.enter(parent)?;
        match n.kind {
            Kind::Dir if self.rights == Rights::Plain => Ok(make_dir(&self.path(&n.path))?),
            Kind::Dir => self.folder(n, content),
            Kind::File => self.file(n, name, content),
            Kind::Hardlink => {
                let (up, first) = n.link.rsplit_once('/').unwrap_or(("", &n.link));
                ensure!(plain(first), "unzulässiger Pfad im Backup, übersprungen");
                let _open = self.dir(up)?;
                let (from, to) = (self.path(&n.link), self.path(&n.path));
                if fs::symlink_metadata(&to).is_ok() {
                    fs::remove_file(&to)?;
                }
                fs::hard_link(from, to).with_context(|| format!("Hardlink auf {}", n.link))
            }
            _ => Ok(()), // gibt es in Sicherungen von Windows nicht
        }
    }
}
