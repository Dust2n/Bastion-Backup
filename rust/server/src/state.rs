//! Zustand des Servers: Schlüssel, Zertifikat und Speicherorte.

use crate::auth::{Limiter, Principal};
use crate::certificate::{Certificates, certified};
use crate::db::{Db, now};
use crate::events::Speeds;
use crate::lockclock::LockClock;
use crate::share::{Login, Share};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
pub use bastion_core::human;
use bastion_core::store::{self, Store};
use bastion_core::{model::Id, random};
use ring::signature::Ed25519KeyPair;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};

pub struct Server {
    pub dir: PathBuf,
    pub port: u16,
    /// Adresse, an der er lauscht.
    pub ip: IpAddr,
    /// Netzwerkstart mit `-pxe` eingeschaltet.
    pub pxe: bool,
    pub pxe_services: crate::pxe::Services,
    pub db: Db,
    /// Für Sperrfristen und Freigaben, nicht für Anzeigen.
    pub lock_clock: LockClock,
    pub vault: [u8; 32],
    repo_key: [u8; 32],
    sign_key: Ed25519KeyPair,
    pub cert: CertificateDer<'static>,
    pub login: Limiter,
    pub codes: Limiter,
    pub events: broadcast::Sender<Arc<str>>,
    pub speeds: Speeds,
    pub lists: Mutex<crate::explore::Lists>,
    /// Einreihen geht nur nacheinander, sonst entstehen doppelte Backups.
    pub enqueue: Mutex<()>,
    /// Agents, deren Sicherung gerade geprüft und gespeichert wird.
    pub saving: Mutex<HashSet<String>>,
    /// Solange die Bereinigung läuft, beginnt keine Sicherung.
    pub cleaning: AtomicBool,
    stop: AtomicBool,
    pub scrubbing: Mutex<()>,
    pub verifying: Mutex<()>,
    pub machines: Mutex<()>,
    pub refs: Mutex<HashMap<(String, bool), Arc<crate::agents::Refs>>>,
    pub binaries: Mutex<HashMap<String, Binary>>,
    pub certificates: Arc<Certificates>,
    pub indexes: crate::files::Indexes,
    pub exports: Mutex<HashMap<String, crate::exports::Order>>,
    /// Pläne, deren Sicherungen gerade umziehen.
    pub moving: Mutex<HashSet<i64>>,
    pub metrics: Mutex<VecDeque<serde_json::Value>>,
    stores: Mutex<HashMap<i64, Arc<Store>>>,
    pub smart: crate::disks::Smart,
    /// Was an den eigenen Festplatten nicht stimmt.
    pub disk_problems: Mutex<Vec<String>>,
    silent: Silent,
    /// VMware-Hosts ohne Agent dazwischen.
    pub direct: Mutex<crate::vmware::Direct>,
    agent_store: Mutex<HashMap<String, i64>>,
    wake: Mutex<HashMap<String, Arc<Notify>>>,
}

/// So lange wartet eine Anzeige auf einen Speicherort.
const ANSWER: Duration = Duration::from_secs(3);

/// Ordner, die gerade nicht antworten. Ist ein NAS ausgeschaltet, hängt jeder
/// Zugriff auf seine Freigabe minutenlang und mit ihm sonst die Oberfläche.
#[derive(Default)]
struct Silent(Mutex<HashMap<PathBuf, Arc<AtomicBool>>>);

impl Silent {
    /// Fragt nebenher und wartet höchstens `wait`. Solange eine Frage hängt,
    /// kommt für diesen Ordner keine zweite dazu.
    fn ask<T: Send + 'static>(&self, dir: &Path, wait: Duration, f: impl FnOnce(&Path) -> Result<T> + Send + 'static) -> Result<T> {
        const SILENT: &str = "antwortet nicht. Ist das NAS eingeschaltet und erreichbar?";
        ensure!(lock(&self.0).get(dir).is_none_or(|back| back.load(SeqCst)), SILENT);
        let (back, path) = (Arc::new(AtomicBool::new(false)), dir.to_owned());
        let (tx, rx) = std::sync::mpsc::channel();
        let done = back.clone();
        std::thread::spawn(move || {
            let r = f(&path);
            done.store(true, SeqCst);
            _ = tx.send(r);
        });
        match rx.recv_timeout(wait) {
            Ok(r) => r,
            Err(_) => {
                lock(&self.0).insert(dir.to_owned(), back);
                bail!(SILENT)
            }
        }
    }
}

/// Veröffentlichte Version des Agents.
#[derive(Clone, Serialize)]
pub struct Binary {
    pub os_arch: String,
    pub version: String,
    pub path: String,
    pub sha256: String,
    pub signature: String,
    pub size: u64,
}

pub fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Schreibt eine Datei, die nur der Server lesen darf.
pub fn write_private(p: &Path, b: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p).with_context(|| p.display().to_string())?;
    f.write_all(b)?;
    Ok(f.sync_all()?)
}

/// Liest einen Schlüssel und legt ihn beim ersten Start an.
fn load_key(p: &Path) -> Result<[u8; 32]> {
    match fs::read(p) {
        Ok(b) => b.try_into().ok().with_context(|| format!("{} ist beschädigt", p.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let k = random()?;
            write_private(p, &k)?;
            Ok(k)
        }
        Err(e) => Err(e).with_context(|| p.display().to_string()),
    }
}

/// Eigenes Zertifikat. Die Agents merken sich seinen Fingerabdruck.
fn load_cert(cert: &Path, key: &Path) -> Result<CertificateDer<'static>> {
    if !cert.exists() {
        let host = hostname();
        let mut p = rcgen::CertificateParams::new(vec![host.clone(), "localhost".into(), "127.0.0.1".into(), "::1".into()])?;
        p.distinguished_name = rcgen::DistinguishedName::new();
        p.distinguished_name.push(rcgen::DnType::CommonName, host);
        p.distinguished_name.push(rcgen::DnType::OrganizationName, "Bastion Backup");
        let year = jiff::ZonedDateTime::now().year();
        (p.not_before, p.not_after) = (rcgen::date_time_ymd(i32::from(year) - 1, 1, 1), rcgen::date_time_ymd(i32::from(year) + 20, 1, 1));
        p.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let k = rcgen::KeyPair::generate()?;
        write_private(key, k.serialize_pem().as_bytes())?;
        write_private(cert, p.self_signed(&k)?.pem().as_bytes())?;
        log!("Selbstsigniertes Zertifikat erstellt: {}", cert.display());
    }
    CertificateDer::from_pem_file(cert).with_context(|| cert.display().to_string())
}

pub fn hostname() -> String {
    rustix::system::uname().nodename().to_string_lossy().into_owned()
}

/// Freier und gesamter Platz.
pub fn disk_free(p: &Path) -> Option<(i64, i64)> {
    let s = rustix::fs::statvfs(p).ok()?;
    let size = |blocks: u64| i64::try_from(blocks.saturating_mul(s.f_frsize)).unwrap_or(i64::MAX);
    (s.f_blocks > 0).then(|| (size(s.f_bavail), size(s.f_blocks)))
}

/// Laufwerk unter einem Speicherort.
pub struct Volume {
    /// Frei und gesamt.
    pub space: Option<(i64, i64)>,
    pub device: Option<u64>,
}

pub struct Storage {
    pub id: i64,
    pub name: String,
    pub kind: String,
    /// Wie eingetragen: ein Ordner oder die Adresse einer Freigabe.
    pub address: String,
    /// Wo er auf diesem Server liegt.
    pub path: PathBuf,
    pub username: String,
    pub default: bool,
    pub created: i64,
}

impl Server {
    pub fn open(dir: &Path, port: u16) -> Result<Self> {
        for d in ["", "keys", "tls", "agents", "rescue", "pxe", "snapshots", "cache"] {
            DirBuilder::new().recursive(true).mode(0o700).create(dir.join(d)).with_context(|| dir.join(d).display().to_string())?;
        }
        let db = Db::open(&dir.join("bastion.db")).context("Datenbank")?;
        let keys = dir.join("keys");
        let repo_key = match std::env::var("BASTION_REPO_KEY") {
            Ok(k) if !k.is_empty() => STANDARD.decode(k)?.try_into().ok().context("BASTION_REPO_KEY: 32 Byte nötig")?,
            _ => load_key(&keys.join("repo.key"))?,
        };
        let sign_key = Ed25519KeyPair::from_seed_unchecked(&load_key(&keys.join("signing.key"))?).ok().context("signing.key")?;
        let cert = load_cert(&dir.join("tls/cert.pem"), &dir.join("tls/key.pem")).context("TLS")?;
        let key = PrivateKeyDer::from_pem_file(dir.join("tls/key.pem")).context("tls/key.pem")?;
        let s = Self {
            certificates: Arc::new(Certificates::new(certified(vec![cert.clone()], &key).context("TLS")?)),
            dir: dir.to_owned(),
            port,
            ip: Ipv4Addr::UNSPECIFIED.into(),
            pxe: false,
            pxe_services: Default::default(),
            lock_clock: LockClock::open(&db).context("Uhr für Sperrfristen")?,
            db,
            vault: load_key(&keys.join("vault.key"))?,
            repo_key,
            sign_key,
            cert,
            login: Limiter::new(10, Duration::from_secs(300)),
            codes: Limiter::new(10, Duration::from_secs(60)),
            events: broadcast::channel(256).0,
            speeds: Speeds::default(),
            lists: Mutex::default(),
            enqueue: Mutex::default(),
            saving: Mutex::default(),
            cleaning: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            scrubbing: Mutex::default(),
            verifying: Mutex::default(),
            machines: Mutex::default(),
            refs: Mutex::default(),
            binaries: Mutex::default(),
            indexes: Default::default(),
            exports: Mutex::default(),
            moving: Mutex::default(),
            metrics: Mutex::default(),
            stores: Mutex::default(),
            smart: Default::default(),
            disk_problems: Mutex::default(),
            silent: Silent::default(),
            direct: Mutex::default(),
            agent_store: Mutex::default(),
            wake: Mutex::default(),
        };
        s.init_storages().context("Speicherorte")?;
        s.ensure_admin()?;
        s.scan_binaries()?;
        // Ohne dieses Zertifikat geht die Oberfläche über die andere Adresse
        if let Err(e) = s.load_web_certificate() {
            log!("Zertifikat für die Weboberfläche nicht geladen: {e:#}");
        }
        Ok(s)
    }

    pub fn path(&self, p: &[&str]) -> PathBuf {
        p.iter().fold(self.dir.clone(), |d, x| d.join(x))
    }

    pub fn tls_config(&self) -> Result<rustls::ServerConfig> {
        let mut c = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(self.certificates.clone());
        c.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(c)
    }

    pub fn fingerprint(&self) -> String {
        Id::of(&self.cert).to_string()
    }

    /// Prüfwert des öffentlichen Schlüssels für `curl --pinnedpubkey`.
    pub fn key_pin(&self) -> Result<String> {
        // Aus dem Zertifikat: Schlüsseldateien gibt es in mehreren Formaten, die von Go liest rcgen nicht
        let (_, cert) = x509_parser::parse_x509_certificate(&self.cert)?;
        Ok(STANDARD.encode(Id::of(cert.public_key().raw).0))
    }

    /// Adresse für die Agents.
    pub fn public_url(&self) -> String {
        let u = self.db.setting("public_url", "");
        if u.is_empty() { format!("https://{}:{}", hostname(), self.port) } else { u.trim_end_matches('/').to_owned() }
    }

    /// Adresse für diesen Rechner selbst.
    pub fn local_url(&self) -> String {
        let ip = if self.ip.is_unspecified() { Ipv4Addr::LOCALHOST.into() } else { self.ip };
        format!("https://{}", SocketAddr::new(ip, self.port))
    }

    /// Schlüssel, mit dem Agents Updates prüfen.
    pub fn signing_key(&self) -> String {
        STANDARD.encode(ring::signature::KeyPair::public_key(&self.sign_key))
    }

    /// Liest `agents/<os>-<arch>/` und signiert die Programme für Updates.
    pub fn scan_binaries(&self) -> Result<()> {
        let mut found = HashMap::new();
        for d in fs::read_dir(self.path(&["agents"]))? {
            let d = d?;
            let name = d.file_name().to_string_lossy().into_owned();
            for exe in ["bastion-agent.exe", "bastion-agent"] {
                let Ok(b) = fs::read(d.path().join(exe)) else { continue };
                let sum = Id::of(&b).to_string();
                let version = fs::read_to_string(d.path().join("VERSION")).unwrap_or_default().trim().to_owned();
                let signature = STANDARD.encode(self.sign_key.sign(sum.as_bytes()));
                let path = format!("agents/{name}/{exe}");
                found.insert(name.clone(), Binary { os_arch: name.clone(), version, path, sha256: sum, signature, size: b.len() as u64 });
            }
        }
        *lock(&self.binaries) = found;
        Ok(())
    }

    /// Neuere Version für einen Agent, wenn es eine gibt.
    pub fn update_for(&self, os: &str, arch: &str, version: &str) -> Option<Binary> {
        lock(&self.binaries).get(&format!("{os}-{arch}")).filter(|b| !b.version.is_empty() && b.version != version).cloned()
    }

    // ---------- Wartende Agents ----------

    pub fn stopping(&self) -> bool {
        self.stop.load(SeqCst)
    }

    /// Beendet das Warten aller Agents.
    pub fn stop(&self) {
        self.stop.store(true, SeqCst);
        lock(&self.wake).values().for_each(|w| w.notify_one());
    }

    pub fn waiter(&self, agent: &str) -> Arc<Notify> {
        lock(&self.wake).entry(agent.to_owned()).or_default().clone()
    }

    pub fn wake(&self, agent: &str) {
        self.waiter(agent).notify_one();
    }

    // ---------- Speicherorte ----------

    fn init_storages(&self) -> Result<()> {
        let new = self.db.count("SELECT COUNT(*) FROM storages", [])? == 0;
        if new {
            let path = self.db.setting("repo_dir", &self.path(&["repo"]).to_string_lossy());
            self.db.exec("INSERT INTO storages(name,kind,path,is_default,created) VALUES('Standard','local',?,1,?)", (path, now()))?;
        }
        let def = self.default_storage()?;
        self.db.exec("UPDATE snapshots SET storage_id=? WHERE storage_id=0", [def])?;
        match self.store(def) {
            Err(e) if new => Err(e),
            // Freigabe nicht eingehängt: trotzdem starten, damit die
            // Oberfläche es zeigt und die anderen Speicherorte arbeiten
            Err(e) => {
                log!("Standard-Speicherort nicht verfügbar: {e:#}");
                Ok(())
            }
            Ok(_) => Ok(()),
        }
    }

    pub fn default_storage(&self) -> Result<i64> {
        self.db.get("SELECT id FROM storages WHERE is_default=1 ORDER BY id LIMIT 1", [])?.context("kein Standard-Speicherort")
    }

    pub fn storages(&self) -> Result<Vec<Storage>> {
        let sql = "SELECT id,name,kind,path,COALESCE(username,''),is_default,created FROM storages ORDER BY id";
        Ok(self.db.rows(sql, [], |r| {
            let (id, kind, address): (i64, String, String) = (r.get(0)?, r.get(2)?, r.get(3)?);
            Ok(Storage {
                path: if kind == "local" { PathBuf::from(&address) } else { self.share_dir(id) },
                id,
                name: r.get(1)?,
                kind,
                address,
                username: r.get(4)?,
                default: r.get(5)?,
                created: r.get(6)?,
            })
        })?)
    }

    pub fn storage(&self, id: i64) -> Result<Storage> {
        self.storages()?.into_iter().find(|s| s.id == id).with_context(|| format!("Speicherort {id} existiert nicht"))
    }

    /// Ordner für eine Freigabe. Er liegt nicht bei den Daten des Servers,
    /// damit niemand mit ihnen auch die Backups auf dem NAS löscht.
    pub fn share_dir(&self, id: i64) -> PathBuf {
        let own = crate::auth::sha(&self.dir.to_string_lossy());
        Path::new("/run/bastion-server").join(&own[..12]).join(id.to_string())
    }

    /// Hängt den Speicherort ein, falls er eine Freigabe ist.
    fn connector(&self, x: &Storage) -> Result<impl FnOnce() -> Result<()> + Send + 'static> {
        let (dir, mut known) = (x.path.clone(), None);
        let disk = (x.kind == "disk").then(|| x.address.clone());
        if ["smb", "nfs"].contains(&&*x.kind) {
            let secret: Option<Vec<u8>> = self.db.get("SELECT secret FROM storages WHERE id=?", [x.id])?.flatten();
            let password =
                secret.filter(|b| !b.is_empty()).map_or(Ok(String::new()), |b| self.unseal(&b)).context("Passwort der Freigabe")?;
            known = Some((Share::parse(&x.kind, &x.address)?, Login { user: x.username.clone(), password }));
        }
        Ok(move || match (known, disk) {
            (Some((share, login)), _) => share.connect(&login, &dir),
            (_, Some(address)) => crate::share::once(&dir, || crate::disks::connect(&address, &dir)),
            _ => Ok(()),
        })
    }

    /// Öffnet einen Speicherort, jeden nur einmal.
    pub fn store(&self, id: i64) -> Result<Arc<Store>> {
        let row = self.storage(id)?;
        let there = self.connector(&row)?().and_then(|()| Ok(store::look(&row.path)?));
        self.opened(row, there)
    }

    /// Für Anzeigen: Ein stummes NAS hält sie nicht auf. Ein Backup darf
    /// dagegen warten, wenn der Speicherort nur ausgelastet ist.
    pub fn volume(&self, id: i64) -> Result<Volume> {
        let row = self.storage(id)?;
        let connect = self.connector(&row)?;
        let look = |p: &Path| {
            connect()?;
            Ok((store::look(p)?, Volume { space: disk_free(p), device: fs::metadata(p).ok().map(|m| m.dev()) }))
        };
        let (there, v) = self.silent.ask(&row.path, ANSWER, look).with_context(|| format!("{}: {}", row.name, row.address))?;
        self.opened(row, Ok(there)).map(|_| v)
    }

    /// `there`: ob in dem Ordner ein Speicher liegt. Danach fragt der Aufrufer
    /// vor der Sperre, damit niemand anderes auf die Antwort wartet.
    fn opened(&self, row: Storage, there: Result<bool>) -> Result<Arc<Store>> {
        let id = row.id;
        let there = there.with_context(|| format!("{}: {}", row.name, row.address))?;
        // Die Sperre gilt auch beim Öffnen: Zwei offene Speicher im selben
        // Ordner wüssten nichts voneinander.
        let mut stores = lock(&self.stores);
        if let Some(s) = stores.get(&id).filter(|_| there) {
            return Ok(s.clone());
        }
        // Ein Speicherort mit Sicherungen kann nicht leer sein. Dann ist die
        // Freigabe nicht eingehängt, und wir würden daneben neu anfangen.
        if !there && self.db.count("SELECT EXISTS (SELECT 1 FROM snapshots WHERE storage_id=? AND deleted=0)", [id])? > 0 {
            bail!(
                "{}: unter {} liegen keine Bastion-Daten mehr. Ist das Laufwerk oder die Freigabe eingehängt? Sind die Daten verloren, die Backups dieses Speicherorts löschen, dann legt Bastion ihn neu an",
                row.name,
                row.address
            );
        }
        let s = Arc::new(Store::open(&row.path, &self.repo_key).with_context(|| row.name)?);
        stores.insert(id, s.clone());
        Ok(s)
    }

    /// Schließt einen Speicherort, der gelöscht wurde.
    pub fn forget_store(&self, id: i64) -> Result<()> {
        lock(&self.stores).remove(&id).map_or(Ok(()), |s| s.seal())
    }

    pub fn repo_key(&self) -> &[u8; 32] {
        &self.repo_key
    }

    pub fn plan_storage(&self, plan: i64) -> Result<i64> {
        match self.db.get("SELECT storage_id FROM plans WHERE id=?", [plan])? {
            Some(id) if id != 0 => Ok(id),
            _ => self.default_storage(),
        }
    }

    pub fn snapshot_storage(&self, snapshot: &str) -> Result<i64> {
        match self.db.get("SELECT storage_id FROM snapshots WHERE id=?", [snapshot])? {
            Some(id) if id != 0 => Ok(id),
            _ => self.default_storage(),
        }
    }

    pub fn set_agent_store(&self, agent: &str, storage: i64) {
        lock(&self.agent_store).insert(agent.to_owned(), storage);
    }

    /// Speicherort, mit dem ein Agent oder Rettungssystem gerade arbeitet.
    pub fn store_for(&self, p: &Principal) -> Result<(Arc<Store>, i64)> {
        let id = if let Some(r) = &p.restore {
            self.snapshot_storage(&r.snapshot)?
        } else {
            let known = lock(&self.agent_store).get(&p.agent).copied();
            // nach einem Neustart des Servers steht es noch beim Auftrag
            let sql = "SELECT storage_id FROM jobs WHERE agent_id=? AND status='running' AND storage_id>0 ORDER BY id DESC LIMIT 1";
            match known.map_or_else(|| self.db.get(sql, [&p.agent]), |id| Ok(Some(id)))? {
                Some(id) => {
                    self.set_agent_store(&p.agent, id);
                    id
                }
                None => self.default_storage()?,
            }
        };
        Ok((self.store(id)?, id))
    }

    fn open_stores(&self) -> Vec<Arc<Store>> {
        lock(&self.stores).values().cloned().collect()
    }

    /// Begrenzt, was ein Stromausfall von einem langen Upload mitnimmt.
    pub fn flush_stores(&self) {
        for s in self.open_stores() {
            if let Err(e) = s.flush() {
                log!("Speicherort {}: {e:#}", s.dir().display());
            }
        }
    }

    /// Schließt alles ab, damit der nächste Start schnell ist.
    pub fn close_stores(&self) {
        for s in self.open_stores() {
            if let Err(e) = s.seal().and_then(|()| s.save_cache()) {
                log!("Speicherort {}: {e:#}", s.dir().display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn silent_folders_do_not_hold_anyone_up() {
        let (s, short) = (Silent::default(), Duration::from_millis(50));
        let (nas, other) = (Path::new("/nas"), Path::new("/andere"));
        let (go, wait) = std::sync::mpsc::channel::<()>();
        assert!(s.ask(nas, short, move |_| Ok(wait.recv().is_ok())).is_err());
        // Solange die Frage hängt: sofort ein Fehler, ohne eine zweite zu stellen
        let begun = Instant::now();
        assert!(s.ask(nas, Duration::from_secs(9), |_| -> Result<()> { unreachable!() }).is_err());
        assert!(begun.elapsed() < Duration::from_secs(5) && s.ask(other, Duration::from_secs(9), |_| Ok(7)).unwrap() == 7);
        go.send(()).unwrap();
        while s.ask(nas, Duration::from_secs(9), |_| Ok(8)).is_err() {
            std::thread::sleep(short);
        }
        assert!(s.ask(nas, Duration::from_secs(9), |_| -> Result<()> { bail!("weg") }).is_err());
    }
}
