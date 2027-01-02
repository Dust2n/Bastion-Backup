//! Sicherung des Servers selbst.
//!
//! Ohne `keys/repo.key` und die Datenbank sind alle Sicherungen wertlos. Beides
//! liegt deshalb täglich, mit einem Passwort verschlüsselt, in jedem
//! Speicherort. Daraus entsteht auf einem neuen Rechner derselbe Server:
//! `bastion-server restore -from DATEI|SPEICHERORT -data ORDNER`

use crate::auth::User;
use crate::db::{Db, now};
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::jobs::local;
use crate::schedule::clock;
use crate::state::{Server, hostname, write_private};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bastion_core::model::Snapshot;
use bastion_core::random;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

const MAGIC: &[u8] = b"BASTIONSRV1\n";
const SALT: usize = 16;
const FOLDER: &str = "server-backup";
const KEEP: usize = 14;
const FILES: [&str; 4] = ["keys/signing.key", "keys/vault.key", "tls/cert.pem", "tls/key.pem"];

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: String,
    time: String,
    hostname: String,
    public_url: String,
    fingerprint: String,
}

fn key(pass: &str, salt: &[u8]) -> Result<LessSafeKey> {
    let mut k = [0; 32];
    scrypt::scrypt(pass.as_bytes(), salt, &scrypt::Params::new(15, 8, 1)?, &mut k)?;
    Ok(LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &k).expect("Schlüssel hat 32 Byte")))
}

fn encrypt(mut plain: Vec<u8>, pass: &str) -> Result<Vec<u8>> {
    let (salt, nonce) = (random::<SALT>()?, random::<NONCE_LEN>()?);
    key(pass, &salt)?
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(MAGIC), &mut plain)
        .ok()
        .context("Verschlüsseln")?;
    Ok([MAGIC, &salt, &nonce, &plain].concat())
}

fn decrypt(b: &[u8], pass: &str) -> Result<Vec<u8>> {
    let b = b.strip_prefix(MAGIC).context("kein Bastion-Server-Backup")?;
    let (salt, b) = b.split_at_checked(SALT).context("Datei beschädigt")?;
    let (nonce, data) = b.split_first_chunk::<NONCE_LEN>().context("Datei beschädigt")?;
    let mut data = data.to_vec();
    let n = key(pass, salt)?
        .open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(MAGIC), &mut data)
        .ok()
        .context("Passwort falsch oder Datei beschädigt")?
        .len();
    data.truncate(n);
    Ok(data)
}

fn file_name() -> String {
    local(now(), "bastion-server-%Y%m%d-%H%M%S.bsb")
}

/// Löscht die Datei auch dann, wenn unterwegs etwas schiefgeht.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Server {
    fn build_backup(&self, pass: &str) -> Result<Vec<u8>> {
        let copy = Temp(self.path(&["cache", &format!("db-export-{:016x}.db", u64::from_le_bytes(random()?))]));
        // eine in sich stimmige Kopie der laufenden Datenbank
        self.db.exec("VACUUM INTO ?", [copy.0.to_string_lossy()]).context("Datenbank exportieren")?;
        let manifest = Manifest {
            version: crate::VERSION.into(),
            time: jiff::Timestamp::now().to_string(),
            hostname: hostname(),
            public_url: self.public_url(),
            fingerprint: self.fingerprint(),
        };
        let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
        let mut add = |name: &str, data: &[u8]| -> Result<()> {
            z.start_file(name, SimpleFileOptions::default())?;
            Ok(z.write_all(data)?)
        };
        add("manifest.json", &serde_json::to_vec_pretty(&manifest)?)?;
        add("bastion.db", &fs::read(&copy.0)?)?;
        // der benutzte Schlüssel, er kann auch aus der Umgebung stammen
        add("keys/repo.key", self.repo_key())?;
        for f in FILES {
            add(f, &fs::read(self.dir.join(f)).context(f)?)?;
        }
        encrypt(z.finish()?.into_inner(), pass)
    }

    fn backup_pass(&self) -> Option<String> {
        let b = STANDARD.decode(self.db.setting("dr_passphrase", "")).ok()?;
        self.unseal(&b).ok().filter(|p| !p.is_empty())
    }

    /// Schreibt eine Server-Sicherung in jeden Speicherort.
    pub fn back_up_server(&self, by: &str) -> Result<Value> {
        let mut st = json!({"time": now(), "ok": false, "message": "", "locations": null, "offsite": false, "size": 0});
        let r = self.write_backups(&mut st);
        match &r {
            Ok(()) => self.db.audit(by, "server_backup", st["message"].as_str().unwrap_or("")),
            Err(e) => st["message"] = json!(format!("{e:#}")),
        }
        self.db.set_setting("dr_status", &st.to_string())?;
        r.map(|()| st)
    }

    fn write_backups(&self, st: &mut Value) -> Result<()> {
        let pass = self.backup_pass().context("kein Passwort für das Server-Backup festgelegt")?;
        let data = self.build_backup(&pass)?;
        st["size"] = json!(data.len());
        let (name, own) = (file_name(), fs::canonicalize(&self.dir)?);
        let (mut done, mut errors, mut offsite) = (vec![], vec![], false);
        for x in self.storages()? {
            let write = || -> Result<bool> {
                let store = self.store(x.id)?;
                let dir = store.dir().join(FOLDER);
                let part = dir.join(format!("{name}.tmp"));
                fs::create_dir_all(&dir)?;
                write_private(&part, &data)?;
                fs::rename(&part, dir.join(&name))?;
                let mut old = backups(&dir);
                old.truncate(old.len().saturating_sub(KEEP));
                old.iter().try_for_each(fs::remove_file)?;
                Ok(!fs::canonicalize(store.dir())?.starts_with(&own))
            };
            match write() {
                Ok(outside) => {
                    offsite |= outside;
                    done.push(x.name);
                }
                Err(e) => errors.push(format!("{}: {e:#}", x.name)),
            }
        }
        ensure!(!done.is_empty(), "in keinen Speicherort geschrieben: {}", errors.join("; "));
        let mut msg = format!("Gesichert nach: {}", done.join(", "));
        if !errors.is_empty() {
            msg += &format!(" · Fehler: {}", errors.join("; "));
        }
        if !offsite {
            msg += " · Achtung: nur auf diesem Server – einen Speicherort auf einem anderen Gerät anlegen";
        }
        (st["ok"], st["message"], st["locations"], st["offsite"]) = (json!(errors.is_empty()), json!(msg), json!(done), json!(offsite));
        Ok(())
    }
}

/// Server-Sicherungen in einem Ordner, die neueste zuletzt.
fn backups(dir: &Path) -> Vec<PathBuf> {
    let all = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    let mut all: Vec<_> = all
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("bastion-server-") && n.ends_with(".bsb")))
        .collect();
    all.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    all
}

// ---------- Oberfläche ----------

pub fn show(s: &App, _: &Req, _: &User) -> Reply {
    let last: Value = serde_json::from_str(&s.db.setting("dr_status", "null")).unwrap_or_default();
    json(&json!({"passphrase_set": !s.db.setting("dr_passphrase", "").is_empty(), "time": s.db.setting("dr_time", "02:15"), "last": last}))
}

pub fn save(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Change {
        passphrase: String,
        time: String,
    }
    let q: Change = r.json()?;
    let time = if q.time.is_empty() { None } else { Some(clock(&q.time).code(400)?) };
    if !q.passphrase.is_empty() {
        if q.passphrase.chars().count() < 12 {
            return fail(400, "Das Passwort muss mindestens 12 Zeichen haben");
        }
        s.db.set_setting("dr_passphrase", &STANDARD.encode(s.seal(&q.passphrase)?))?;
        s.db.audit(&u.name, "server_backup_passphrase", "geändert");
    }
    if let Some(t) = time {
        s.db.set_setting("dr_time", &t.strftime("%H:%M").to_string())?;
    }
    ok()
}

pub fn run(s: &App, _: &Req, u: &User) -> Reply {
    json(&s.back_up_server(&u.name)?)
}

pub fn fetch(s: &App, _: &Req, u: &User) -> Reply {
    let Some(pass) = s.backup_pass() else { return fail(409, "Zuerst ein Passwort für das Server-Backup festlegen") };
    let data = s.build_backup(&pass)?;
    s.db.audit(&u.name, "server_backup_download", "");
    crate::files::send(&file_name(), data)
}

// ---------- Wiederherstellen, bevor der Server startet ----------

fn newest(from: &Path) -> Result<PathBuf> {
    if !fs::metadata(from).with_context(|| from.display().to_string())?.is_dir() {
        return Ok(from.to_owned());
    }
    let mut all = [backups(from), backups(&from.join(FOLDER))].concat();
    all.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    all.pop().with_context(|| format!("kein Server-Backup (bastion-server-*.bsb) in {}", from.display()))
}

/// `bastion-server restore`: richtet einen neuen Server ein.
pub fn restore(mut args: impl Iterator<Item = String>) -> Result<()> {
    let (mut from, mut data, mut force) = (None, PathBuf::from(crate::DATA), false);
    while let Some(a) = args.next() {
        let mut value = || args.next().map(PathBuf::from).with_context(|| format!("Wert für {a} fehlt"));
        match a.trim_start_matches('-') {
            "from" => from = Some(value()?),
            "data" => data = value()?,
            "force" => force = true,
            _ => bail!("Verwendung: bastion-server restore -from DATEI|ORDNER [-data ORDNER] [-force]"),
        }
    }
    let file = newest(&from.context("Verwendung: bastion-server restore -from DATEI|ORDNER [-data ORDNER] [-force]")?)?;
    println!("Server-Backup: {}", file.display());
    let pass = match std::env::var("BASTION_RESTORE_PASSPHRASE") {
        Ok(p) if !p.is_empty() => p,
        _ => {
            print!("Passwort des Server-Backups: ");
            std::io::stdout().flush()?;
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            line.trim_end_matches(['\r', '\n']).to_owned()
        }
    };
    unpack(&fs::read(&file)?, &data, &pass, force)?;
    println!("Jetzt den Server mit -data {} starten", data.display());
    Ok(())
}

/// Ob ein Server die Datenbank offen hat. Er schriebe sonst in die beiseite
/// gelegte weiter. SQLite verlässt WAL nur, wenn sonst niemand verbunden ist.
/// Eine beschädigte Datenbank hält nicht auf.
fn in_use(db: &Path) -> bool {
    use rusqlite::{Connection, ErrorCode, OpenFlags};
    let leave = || {
        let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        c.busy_timeout(std::time::Duration::from_secs(1))?;
        c.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get::<_, String>(0))
    };
    match leave() {
        Ok(mode) => mode == "wal",
        Err(e) => matches!(e.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)),
    }
}

fn unpack(file: &[u8], data: &Path, pass: &str, force: bool) -> Result<()> {
    let mut z = zip::ZipArchive::new(Cursor::new(decrypt(file, pass)?)).context("Inhalt beschädigt")?;
    let mut files = BTreeMap::new();
    for i in 0..z.len() {
        let (mut f, mut b) = (z.by_index(i)?, vec![]);
        f.read_to_end(&mut b).context("Inhalt beschädigt")?;
        files.insert(f.name().context("Inhalt beschädigt")?.into_owned(), b);
    }
    let m: Manifest = serde_json::from_slice(files.get("manifest.json").map_or(&[], |b| b)).context("Inhalt beschädigt (manifest.json)")?;
    let need = || ["bastion.db", "keys/repo.key"].into_iter().chain(FILES);
    for f in need() {
        ensure!(files.contains_key(f), "Inhalt unvollständig ({f} fehlt)");
    }
    let db = data.join("bastion.db");
    ensure!(
        force || !db.exists(),
        "{} enthält bereits eine Datenbank – mit -force überschreiben (der bisherige Stand wird nach *.before-restore umbenannt)",
        data.display()
    );
    ensure!(!in_use(&db), "der Server läuft noch. Bitte erst anhalten, beim Debian-Paket mit: systemctl stop bastion-server");
    let time: jiff::Timestamp = m.time.parse().context("Inhalt beschädigt (manifest.json)")?;
    println!("Backup vom {}, Server {} (Version {})", local(time.as_second(), "%d.%m.%Y %H:%M"), m.hostname, m.version);
    let stamp = local(now(), "%Y%m%d-%H%M%S");
    let aside = |f: &Path| if f.exists() { fs::rename(f, format!("{}.before-restore-{stamp}", f.display())) } else { Ok(()) };
    // Das Protokoll der alten Datenbank gehört zu ihr und nicht zur neuen
    for ext in ["-wal", "-shm"] {
        aside(&data.join(format!("bastion.db{ext}")))?;
    }
    for name in need() {
        let to = data.join(name);
        fs::create_dir_all(to.parent().expect("liegt in einem Ordner"))?;
        aside(&to)?;
        write_private(&to, &files[name])?;
        println!("  {name}");
    }
    // Das Passwort darin gehört zur bisherigen Datenbank
    aside(&data.join("initial-admin-password.txt"))?;
    let db = Db::open(&db).context("wiederhergestellte Datenbank")?;
    crate::lockclock::restored(&db)?;
    db.set_setting("restore_import_after", &time.as_second().to_string())?;
    println!("Speicherorte (müssen unter diesen Pfaden erreichbar sein):");
    for (name, path) in
        db.rows("SELECT name,path FROM storages ORDER BY id", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
    {
        println!("  {name:<20} {path}");
    }
    println!(
        "Fertig. Zertifikat-Fingerabdruck {} – die Agents verbinden sich wieder, sobald der Server unter {} erreichbar ist.",
        m.fingerprint, m.public_url
    );
    Ok(())
}

/// Läuft einmal nach einer Wiederherstellung: Neuere Sicherungen stehen nur in
/// den Speicherorten. Übernommen wird, was vollständig ist. Der Zeitpunkt sagt
/// nichts darüber, eine importierte Sicherung behält ihren alten.
pub fn import_newer(s: &Server) -> Result<()> {
    if s.db.setting("restore_import_after", "").is_empty() {
        return Ok(());
    }
    let mut n = 0;
    for x in s.storages()? {
        // Beim nächsten Start noch einmal, wenn ein Speicherort fehlt
        let st = s.store(x.id)?;
        for e in fs::read_dir(st.dir().join("snapshots")).into_iter().flatten().flatten() {
            let Ok(data) = fs::read_to_string(e.path()) else { continue };
            let Ok(snap) = serde_json::from_str::<Snapshot>(&data) else { continue };
            if snap.id.is_empty() || s.db.count("SELECT COUNT(*) FROM snapshots WHERE id=?", [&snap.id])? > 0 {
                continue;
            }
            if !matches!(crate::agents::missing_chunks(&snap, &st), Ok(0)) {
                log!("Backup {} unvollständig, nicht übernommen", snap.id);
                continue;
            }
            let time = snap.time.parse::<jiff::Timestamp>().unwrap_or_default().as_second();
            let new = snap.volumes.iter().map(|v| v.new_bytes).sum();
            s.insert_snapshot(&snap, &data, time, new, x.id, 0, s.lock_from(time))?;
            s.save_snapshot_file(st.dir(), &snap.id, &data);
            n += 1;
        }
    }
    s.db.exec("DELETE FROM settings WHERE key='restore_import_after'", [])?;
    if n > 0 {
        s.db.audit("-", "restore_import", &format!("{n} Backups übernommen"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_server() {
        let dir = std::env::temp_dir().join(format!("bastion-in-use-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("bastion.db");
        assert!(!in_use(&file) && !file.exists());
        let db = Db::open(&file).unwrap();
        db.set_setting("x", "1").unwrap();
        assert!(in_use(&file));
        drop(db);
        assert!(!in_use(&file));
        fs::write(&file, "keine Datenbank").unwrap();
        assert!(!in_use(&file));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn encrypted_with_password() {
        let b = encrypt(b"Inhalt".to_vec(), "langes Passwort").unwrap();
        assert_eq!(decrypt(&b, "langes Passwort").unwrap(), b"Inhalt");
        for (b, pass) in [(&b[..], "falsch"), (&b[..b.len() - 1], "langes Passwort"), (&b[..20], "langes Passwort"), (b"PK", "x")] {
            assert!(decrypt(b, pass).is_err());
        }
    }
}
