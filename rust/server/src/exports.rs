//! Sicherungen als Datei (`*.bastion`) herausgeben und wieder
//! aufnehmen: über den Browser oder über einen Ordner dieses Servers, zum
//! Beispiel eine USB-Platte.

use crate::auth::{Right, User, agent_id, allowed, sha, token};
use crate::db::now;
use crate::http::{App, Code, Reply, Req, Upload, attachment, fail, json, ranged};
use crate::jobs::{local, space, storage_full};
use crate::state::{Server, human, lock};
use crate::tasks::{Task, background};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bastion_core::bundle::{MIN_PASS, Scanner, Seal, Writer};
use bastion_core::model::{Id, Info, Snapshot};
use rusqlite::params;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

/// So lange lässt sich ein begonnener Download fortsetzen.
const RESUME: i64 = 86400;

/// Ein Download für den Browser. Das Passwort steht nie in einer Adresse und
/// nach dem Bestellen auch nicht mehr im Speicher.
pub struct Order {
    file: Arc<Export>,
    user: i64,
    expires: i64,
}

/// Eine Exportdatei, deren Inhalt feststeht. Sie lässt sich beliebig oft
/// schreiben, auch erst ab einer Stelle, und ist jedes Mal dieselbe.
struct Export {
    snap: Snapshot,
    info: Info,
    seal: Seal,
    /// Blöcke in der Reihenfolge, in der sie gebraucht werden, mit ihrer
    /// verdichteten Größe.
    blocks: Vec<(Id, u32)>,
    size: u64,
}

fn describe(info: &Info) -> String {
    format!("{} vom {}", info.name(), info.local_time().strftime("%d.%m.%Y %H:%M"))
}

/// Was in die Datei kommt: die ganze Sicherung oder eine VM daraus.
fn selection(s: &Server, id: &str, volume: &str) -> Result<(Snapshot, Info)> {
    let mut snap = s.snapshot(id)?.context("Backup nicht gefunden")?;
    if let Some(host) = s.db.get("SELECT hostname FROM agents WHERE id=?", [&snap.agent_id])? {
        snap.hostname = host; // inzwischen umbenannt
    }
    if !volume.is_empty() {
        snap.volumes.retain(|v| v.key == volume);
        ensure!(snap.kind == "vm" && !snap.volumes.is_empty(), "VM {volume} ist nicht in diesem Backup");
    }
    let info = Info { volume: volume.to_owned(), ..Info::of(&snap) };
    Ok((snap, info))
}

pub fn create(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct New {
        passphrase: String,
        /// Ohne Passwort: Jeder darf die Datei lesen. Ausdrücklich, damit ein
        /// vergessenes Passwort nicht dazu führt.
        open: bool,
        volume: String,
        /// Ordner auf diesem Server, leer = herunterladen.
        folder: String,
    }
    let q: New = r.json()?;
    if q.open && !q.passphrase.is_empty() {
        return fail(400, "Entweder ein Passwort oder ohne Passwort");
    }
    if !q.open && q.passphrase.chars().count() < MIN_PASS {
        return fail(400, format!("das Passwort braucht mindestens {MIN_PASS} Zeichen"));
    }
    let (snap, info) = selection(s, r.param("id"), &q.volume).code(404)?;
    let detail = format!("{}{}", describe(&info), if q.open { " ohne Passwort" } else { "" });
    if q.folder.is_empty() {
        // Dauert bei vielen Dateien kurz, dafür fällt ein Fehler schon hier auf
        let file = Arc::new(Export::new(s, snap, info, &q.passphrase).code(409)?);
        let (t, tok) = (now(), token()?);
        let mut open = lock(&s.exports);
        open.retain(|_, o| o.expires >= t);
        open.insert(tok.clone(), Order { file, user: u.id, expires: t + 300 });
        drop(open);
        s.db.audit(&u.name, "snapshot_export", &detail);
        return json(&json!({"url": format!("/api/exports/{tok}")}));
    }
    if !allowed(&u.role, Right::Admin) {
        return fail(403, "In einen Ordner des Servers exportieren nur Administratoren");
    }
    let folder = Path::new(&q.folder);
    if !folder.is_absolute() || !folder.is_dir() {
        return fail(400, format!("Ordner {} ist auf dem Server nicht vorhanden", q.folder));
    }
    let file = folder.join(info.file_name());
    if file.exists() {
        return fail(409, format!("{} ist schon vorhanden", file.display()));
    }
    let params = json!({"snapshot_id": snap.id, "volume": q.volume, "path": file});
    let task = Task::new(s, 0, "export_file", &params, &u.name, "", "")?;
    s.db.audit(&u.name, "snapshot_export", &format!("{detail} nach {}", file.display()));
    let s = s.clone();
    json(&json!({"job_id": task.start(move |t| to_file(&s, t, &file, snap, info, &q.passphrase))}))
}

pub fn fetch(s: &App, r: &Req, u: &User) -> Reply {
    let token = r.param("token");
    let order = lock(&s.exports).get_mut(token).filter(|o| o.expires >= now() && o.user == u.id).map(|o| {
        o.expires = now() + RESUME;
        o.file.clone()
    });
    let Some(x) = order else { return fail(404, "Der Export ist abgelaufen. Bitte neu starten.") };
    let (s, name) = (s.clone(), x.info.file_name());
    let tag = format!("\"{}\"", &sha(token)[..32]);
    let mut a = ranged(r, x.size, &tag, format!("Export von {}", x.snap.id), move |from, w| {
        let running = |_| if s.stopping() { bail!("Server wurde beendet") } else { Ok(()) };
        x.write(&s, w, from, running).map(drop)
    })?;
    attachment(&mut a, &name)?;
    Ok(a)
}

impl Export {
    fn new(s: &Server, snap: Snapshot, info: Info, pass: &str) -> Result<Self> {
        let st = s.store(s.snapshot_storage(&snap.id)?)?;
        let (mut seen, mut ids) = (HashSet::new(), vec![]);
        snap.refs(
            |id| st.get(id),
            |id| {
                if seen.insert(id) {
                    ids.push(id);
                }
            },
        )?;
        drop(seen);
        let blocks = ids.into_iter().map(|id| Ok((id, st.compressed_len(&id)?.try_into()?))).collect::<Result<_>>()?;
        let mut x = Self { snap, info, seal: Seal::new(pass)?, blocks, size: 0 };
        // Einmal ohne Daten durchzählen
        let out = Writer::sealed(io::sink(), &x.seal, &x.info, 0)?;
        x.blocks.iter().for_each(|(id, z)| out.skip(id, (*z).into()));
        x.size = out.close(&x.snap)?.1;
        Ok(x)
    }

    /// Schreibt die Datei ab der Stelle `from`. `step` erfährt die Größe
    /// bisher und kann abbrechen.
    fn write<W: Write>(&self, s: &Server, w: W, from: u64, step: impl Fn(u64) -> Result<()>) -> Result<W> {
        let st = s.store(s.snapshot_storage(&self.snap.id)?)?;
        let out = Writer::sealed(w, &self.seal, &self.info, from)?;
        for (id, z) in &self.blocks {
            if out.has((*z).into()) {
                out.skip(id, (*z).into());
                continue;
            }
            step(out.size())?;
            let b = st.get_compressed(id)?;
            // Sonst stimmten Größe und Verzeichnis nicht mehr
            ensure!(b.len() == *z as usize, "Datenblock {id} wurde inzwischen neu geschrieben. Bitte neu exportieren");
            out.put_compressed(*id, &b)?;
        }
        out.finish(&self.snap)
    }
}

fn to_file(s: &Server, t: &Task, file: &Path, snap: Snapshot, info: Info, pass: &str) -> Result<String> {
    let x = Export::new(s, snap, info, pass)?;
    // Der richtige Name erscheint erst, wenn die Datei fertig ist
    let part = PathBuf::from(format!("{}.teil", file.display()));
    let f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part).with_context(|| part.display().to_string())?;
    let done = x.write(s, f, 0, |n| t.step(n, x.size)).and_then(|f| {
        f.sync_all().context("Exportdatei schreiben")?;
        fs::rename(&part, file)?;
        Ok(format!("{} geschrieben ({})", file.display(), human(x.size as i64)))
    });
    if done.is_err() {
        let _ = fs::remove_file(&part);
    }
    done
}

// ---------- Aufnehmen ----------

/// Nimmt eine Exportdatei an: als Inhalt der Anfrage oder von einem Pfad auf
/// diesem Server. Das Passwort steht in einem Kopf (Base64). Mit `check`
/// genügt der Anfang der Datei: Ein falsches Passwort fällt so auf, bevor
/// viele Gigabyte unterwegs sind.
pub fn import(s: &App, r: &Req, u: &User, body: Upload) -> Reply {
    let pass = STANDARD.decode(r.header("x-bastion-passphrase")).ok().and_then(|p| String::from_utf8(p).ok());
    let Some(pass) = pass else { return fail(400, "Passwort nicht lesbar") };
    let target = r.query("target").to_owned();
    if !target.is_empty() && s.db.count("SELECT COUNT(*) FROM agents WHERE id=? AND removed=0", [&target])? == 0 {
        return fail(400, "Zielsystem nicht gefunden");
    }
    let path = r.query("path");
    let (src, size, name): (Box<dyn Read + Send>, u64, _) = if path.is_empty() {
        (Box::new(body), r.header("content-length").parse().unwrap_or(0), "Upload")
    } else {
        let f = fs::File::open(path).context("Datei nicht lesbar").code(400)?;
        let size = f.metadata()?.len();
        (Box::new(std::io::BufReader::with_capacity(1 << 20, f)), size, path)
    };
    let scan = Scanner::new(src, &pass).code(400)?;
    importable(s, &scan.info).code(400)?;
    if r.has_query("check") {
        return json(&scan.info);
    }
    let detail = describe(&scan.info);
    let task = {
        // Die Bereinigung löscht, worauf sich keine Sicherung bezieht. Unter
        // dieser Sperre beginnt immer nur eines von beiden.
        let _one = lock(&s.enqueue);
        if s.cleaning.load(SeqCst) {
            return fail(409, "Die Bereinigung läuft gerade. Bitte später noch einmal versuchen.");
        }
        Task::new(s, 0, "import_file", &json!({"path": name, "name": scan.info.name()}), &u.name, "", "")?
    };
    s.db.audit(&u.name, "import", &format!("Exportdatei: {detail}"));
    let (id, s1) = (task.id, s.clone());
    let run = move |t: &Task| take(&s1, t, scan, size, &target);
    if path.is_empty() {
        task.run(run).code(400)?;
    } else {
        task.start(run);
    }
    json(&json!({"job_id": id}))
}

fn importable(s: &Server, i: &Info) -> Result<()> {
    ensure!(!i.snapshot_id.is_empty() && !i.snapshot_id.contains(['/', '\\', '.']), "Exportdatei beschädigt");
    let known = s.db.count("SELECT COUNT(*) FROM snapshots WHERE id=? AND deleted=0", [&i.snapshot_id])?;
    ensure!(known == 0, "Dieses Backup ist auf dem Server schon vorhanden");
    Ok(())
}

fn take(s: &App, t: &Task, scan: Scanner<Box<dyn Read + Send>>, size: u64, target: &str) -> Result<String> {
    let storage = s.default_storage()?;
    let st = s.store(storage)?;
    let (name, id) = (scan.info.name().to_owned(), scan.info.snapshot_id.clone());
    let (mut done, mut fresh) = (0, 0);
    let mut snap = scan.chunks(|id, z| {
        done += z.len() as u64;
        t.step(done, size)?;
        if st.has(&id) {
            return Ok(());
        }
        if let Some((free, reserve)) = space(st.dir()).filter(|(f, r)| f - (z.len() as i64) < *r) {
            bail!(storage_full(free, reserve));
        }
        fresh += z.len() as i64;
        st.put_compressed(id, z)
    })?;
    ensure!(snap.id == id, "Exportdatei beschädigt");
    st.flush()?;
    let missing = crate::agents::missing_chunks(&snap, &st).context("Verzeichnisbaum nicht lesbar")?;
    ensure!(missing == 0, "Backup unvollständig: {missing} Datenblöcke fehlen");

    snap.agent_id = owner(s, &snap, target)?;
    (snap.plan_id, snap.parent) = (0, String::new());
    let time = snap.time.parse::<jiff::Timestamp>().context("Exportdatei beschädigt")?.as_second().min(now());
    if time == now() {
        snap.time = jiff::Timestamp::from_second(time)?.to_string();
    }
    let data = serde_json::to_string(&snap)?;
    s.insert_snapshot(&snap, &data, time, fresh, storage, t.id, s.lock_until())?;
    s.save_snapshot_file(st.dir(), &snap.id, &data);
    s.db.exec("UPDATE jobs SET agent_id=?,snapshot_id=? WHERE id=?", (&snap.agent_id, &snap.id, t.id))?;
    background(s, "Verzeichnis", move |s| {
        s.build_index(&id);
        Ok(())
    });
    let bytes = snap.volumes.iter().map(|v| v.bytes).sum();
    Ok(format!("Backup von {name} vom {} importiert ({})", local(time, "%d.%m.%Y %H:%M"), human(bytes)))
}

impl Server {
    #[allow(clippy::too_many_arguments, reason = "entspricht den Spalten")]
    pub fn insert_snapshot(&self, snap: &Snapshot, data: &str, time: i64, new: i64, storage: i64, job: i64, locked: i64) -> Result<()> {
        let sum = |f: fn(&bastion_core::model::Volume) -> i64| snap.volumes.iter().map(f).fold(0, i64::saturating_add);
        let mut c = self.db.conn()?;
        let tx = c.transaction()?;
        // Was die Bereinigung noch nicht entfernt hat, macht Platz
        tx.execute("DELETE FROM snapshots WHERE id=? AND deleted=1", [&snap.id])?;
        tx.execute(
            "INSERT INTO snapshots(id,agent_id,plan_id,time,kind,files,bytes,new_bytes,data,storage_id,job_id,locked_until)
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                snap.id,
                snap.agent_id,
                snap.plan_id,
                time,
                snap.kind,
                sum(|v| v.files),
                sum(|v| v.bytes),
                new,
                data,
                storage,
                job,
                locked
            ],
        )?;
        Ok(tx.commit()?)
    }
}

/// Zu welchem Rechner eine Sicherung gehört: dem gewählten, dem, von dem sie
/// stammt, oder einem Eintrag ohne Agent, der dafür entsteht.
fn owner(s: &Server, snap: &Snapshot, target: &str) -> Result<String> {
    if !target.is_empty() {
        return Ok(target.to_owned());
    }
    if let Some(id) = s.db.get("SELECT id FROM agents WHERE id=? AND removed=0", [&snap.agent_id])? {
        return Ok(id);
    }
    let sql = "SELECT id FROM agents WHERE imported=1 AND removed=0 AND os=? AND lower(hostname)=lower(?) ORDER BY enrolled LIMIT 1";
    if let Some(id) = s.db.get(sql, [&snap.os, &snap.hostname])? {
        return Ok(id);
    }
    let id = agent_id()?;
    // Das Geheimnis kennt niemand: Mit diesem Eintrag kann sich keiner anmelden
    let sql = "INSERT INTO agents(id,hostname,os,os_version,layout,arch,secret_hash,enrolled,imported) VALUES(?,?,?,?,?,'amd64',?,?,1)";
    s.db.exec(sql, (&id, &snap.hostname, &snap.os, &snap.os_version, json!(snap.layout).to_string(), sha(&token()?), now()))?;
    s.publish("enrolled", &json!(null));
    Ok(id)
}
