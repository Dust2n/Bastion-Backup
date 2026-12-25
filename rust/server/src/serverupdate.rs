//! Den Server über die Weboberfläche aktualisieren, wenn er aus dem
//! Debian-Paket stammt.
//!
//! Der Server prüft das hochgeladene Paket nur. Installieren muss es ein
//! eigener Dienst (`bastion-server install-update`), denn systemd beendet
//! beim Neustart alles, was zum Server gehört. Er hebt vorher das installierte
//! Paket und die Daten auf und spielt beides zurück, wenn die neue Version
//! nicht läuft.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, Upload, fail, json, ok};
use crate::service::{own_platform, packaged, systemctl};
use crate::state::Server;
use anyhow::{Context, Result, bail, ensure};
use bastion_core::model::Id;
use ring::digest::{Context as Hash, SHA256};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PACKAGE: &str = "bastion-server";
const UNIT: &str = "bastion-server-update.service";
const MAX: u64 = 1 << 30;
/// So lange darf die neue Version für ihren Start brauchen, auch wenn sie die
/// Datenbank umstellt.
const START: Duration = Duration::from_secs(180);
const CRASHES: u32 = 5;

/// Neue Version, die schon geprüft ist.
#[derive(Serialize, Deserialize, Clone)]
struct Uploaded {
    version: String,
    sha256: String,
    size: u64,
}

/// Wie das letzte Update ausging.
#[derive(Serialize, Deserialize)]
struct Outcome {
    ok: bool,
    from: String,
    to: String,
    time: i64,
    message: String,
}

/// Ablage im Datenverzeichnis, nur für root lesbar.
struct Place(PathBuf);

impl Place {
    fn new(data: &Path) -> Self {
        Self(data.join("update"))
    }
    fn create(&self) -> Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.0).with_context(|| self.0.display().to_string())
    }
    fn package(&self) -> PathBuf {
        self.0.join("neu.deb")
    }
    fn details(&self) -> PathBuf {
        self.0.join("neu.json")
    }
    fn outcome(&self) -> PathBuf {
        self.0.join("ergebnis.json")
    }
    /// Schreibt der Server mit seiner Version, sobald er läuft.
    fn alive(&self) -> PathBuf {
        self.0.join("laeuft")
    }
    fn old_package(&self) -> PathBuf {
        self.0.join("vorher.deb")
    }
    fn old_data(&self) -> PathBuf {
        self.0.join("vorher")
    }
    fn read<T: for<'a> Deserialize<'a>>(p: &Path) -> Option<T> {
        serde_json::from_slice(&fs::read(p).ok()?).ok()
    }
    fn write(p: &Path, v: &impl Serialize) -> Result<()> {
        let part = p.with_extension("tmp");
        fs::write(&part, serde_json::to_vec(v)?)?;
        Ok(fs::rename(&part, p)?)
    }
    fn forget_upload(&self) {
        let _ = fs::remove_file(self.details());
        let _ = fs::remove_file(self.package());
    }
}

/// Führt ein Programm aus und liefert seine Ausgabe, bei einem Fehler deren Ende.
fn run(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env("NEEDRESTART_SUSPEND", "1")
        .stdin(Stdio::null())
        .output()
        .with_context(|| program.to_owned())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_owned();
    if !out.status.success() {
        let all = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        let last: Vec<_> = all.lines().filter(|l| !l.trim().is_empty()).collect();
        bail!("{program}: {}", last[last.len().saturating_sub(4)..].join(" · "));
    }
    Ok(text(&out.stdout))
}

fn sha256(p: &Path) -> Result<String> {
    let (mut f, mut h, mut buf) = (File::open(p)?, Hash::new(&SHA256), vec![0; 1 << 20]);
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(Id(h.finish().as_ref().try_into()?).to_string()),
            n => h.update(&buf[..n]),
        }
    }
}

/// Warum ein Update hier nicht geht. `None`: Es geht.
fn obstacle() -> Option<&'static str> {
    if !std::env::current_exe().is_ok_and(|e| packaged(&e)) {
        Some("Der Server stammt nicht aus dem Debian-Paket. Auf dem Server mit „bastion-server update -from ORDNER“ aktualisieren.")
    } else if !Path::new("/run/systemd/system").exists() || !rustix::process::geteuid().is_root() {
        Some("Der Server läuft nicht als Dienst von systemd. Das Paket auf dem Server mit „apt install“ installieren.")
    } else {
        None
    }
}

fn busy() -> bool {
    // is-active nennt auch „activating“ mit Fehlercode
    let out = Command::new("systemctl").args(["is-active", UNIT]).output();
    out.is_ok_and(|o| matches!(String::from_utf8_lossy(&o.stdout).trim(), "active" | "activating" | "deactivating"))
}

/// Ist das ein Paket, das hier als Update taugt? Liefert die Version.
fn check(deb: &Path) -> Result<String> {
    let deb = deb.to_str().context("Pfad")?;
    let field = |name| run("dpkg-deb", &["-f", deb, name]);
    let package = field("Package").ok().context("Das ist kein Debian-Paket")?;
    ensure!(package == PACKAGE, "Das ist das Paket „{package}“, gebraucht wird {PACKAGE}");
    let (arch, own) = (field("Architecture")?, own_platform());
    ensure!(own.ends_with(&format!("-{arch}")), "Das Paket ist für {arch}, dieser Server braucht {}", own.trim_start_matches("linux-"));
    let version = field("Version")?;
    ensure!(
        run("dpkg", &["--compare-versions", &version, "ge", crate::VERSION]).is_ok(),
        "Version {version} ist älter als die installierte {}. Zurück geht es nur mit einem Server-Backup",
        crate::VERSION
    );
    // Entpackt alles und fände so einen abgebrochenen Download
    let mut whole = Command::new("dpkg-deb");
    whole.args(["--fsys-tarfile", deb]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    ensure!(whole.status()?.success(), "Das Paket ist beschädigt oder unvollständig");
    Ok(version)
}

pub fn show(s: &App, _: &Req, _: &User) -> Reply {
    let p = Place::new(&s.dir);
    json(&json!({"version": crate::VERSION, "obstacle": obstacle(), "running": busy(), "uploaded": Place::read::<Uploaded>(&p.details()),
        "last": Place::read::<Outcome>(&p.outcome())}))
}

pub fn upload(s: &App, _: &Req, u: &User, body: Upload) -> Reply {
    if let Some(why) = obstacle() {
        return fail(409, why);
    }
    if busy() {
        return fail(409, "Es läuft bereits ein Update");
    }
    let p = Place::new(&s.dir);
    p.create()?;
    p.forget_upload();
    let part = p.0.join(format!("upload-{}", crate::auth::agent_id()?));
    let take = || -> Result<Uploaded> {
        let size = std::io::copy(&mut body.take(MAX + 1), &mut File::create(&part)?).context("Upload abgebrochen")?;
        ensure!(size <= MAX, "Die Datei ist zu groß");
        let new = Uploaded { version: check(&part)?, sha256: sha256(&part)?, size };
        fs::rename(&part, p.package())?;
        Place::write(&p.details(), &new)?;
        Ok(new)
    };
    let r = take();
    let _ = fs::remove_file(&part);
    let detail = match &r {
        Ok(n) => format!("{}, SHA-256 {}", n.version, n.sha256),
        Err(e) => format!("abgelehnt: {e:#}"),
    };
    s.db.audit(&u.name, "server_update_upload", &detail);
    json(&r.code(400)?)
}

pub fn discard(s: &App, _: &Req, _: &User) -> Reply {
    if busy() {
        return fail(409, "Es läuft bereits ein Update");
    }
    Place::new(&s.dir).forget_upload();
    ok()
}

/// Installiert genau das Paket, das die Oberfläche angezeigt hat.
pub fn install(s: &App, r: &Req, u: &User) -> Reply {
    #[derive(Deserialize)]
    struct Body {
        sha256: String,
    }
    let want = r.json::<Body>()?.sha256;
    if let Some(why) = obstacle() {
        return fail(409, why);
    }
    let p = Place::new(&s.dir);
    let Some(new) = Place::read::<Uploaded>(&p.details()).filter(|n| n.sha256 == want) else {
        return fail(409, "Dieses Paket liegt nicht mehr bereit. Bitte noch einmal hochladen");
    };
    let running = s.db.count("SELECT COUNT(*) FROM jobs WHERE status='running'", [])?;
    if running > 0 {
        return fail(409, format!("Es läuft noch etwas ({running}). Bitte unter Aktivitäten warten oder abbrechen"));
    }
    let _ = fs::remove_file(p.outcome());
    let exe = std::env::current_exe()?;
    let unit = format!("--unit={UNIT}");
    let (exe, dir) = (exe.to_str().context("Pfad")?, s.dir.to_str().context("Pfad")?);
    // systemd lässt den Namen nur einmal zu, zwei Klicks starten also nur ein Update
    run("systemd-run", &["--quiet", "--collect", &unit, exe, "install-update", dir]).code(409)?;
    s.db.audit(&u.name, "server_update", &format!("{} → {}", crate::VERSION, new.version));
    ok()
}

/// Meldet dem laufenden Update, dass diese Version arbeitet.
pub fn started(s: &Server) {
    let p = Place::new(&s.dir);
    if p.0.is_dir()
        && let Err(e) = fs::write(p.alive(), crate::VERSION)
    {
        log!("{}: {e}", p.alive().display());
    }
}

// ---------- Der eigene Dienst ----------

/// Packt das installierte Paket wieder ein. Das Original gibt es nicht mehr.
/// Einstellungen unter /etc bleiben draußen und damit unberührt. Sonst hielte
/// dpkg die geänderte Datei für das Original und überschriebe sie beim
/// nächsten Update.
fn repack(p: &Place) -> Result<()> {
    let root = p.0.join("paket");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("DEBIAN"))?;
    let (dir, tar) = (root.to_str().context("Pfad")?, p.0.join("paket.tar"));
    let tar = tar.to_str().context("Pfad")?;
    let info = |name: &str| PathBuf::from(format!("/var/lib/dpkg/info/{PACKAGE}.{name}"));
    let settings = fs::read_to_string(info("conffiles")).unwrap_or_default();
    let files: String =
        fs::read_to_string(info("list"))?.lines().filter(|f| !settings.lines().any(|s| s == *f)).map(|f| format!("{f}\n")).collect();
    let list = p.0.join("paket.txt");
    fs::write(&list, files)?;
    run("tar", &["-C", "/", "-cf", tar, "--no-recursion", "-T", list.to_str().context("Pfad")?])?;
    fs::remove_file(list)?;
    run("tar", &["-C", dir, "-xpf", tar])?;
    for name in ["postinst", "prerm", "postrm", "md5sums"] {
        let from = info(name);
        if from.exists() {
            fs::copy(&from, root.join("DEBIAN").join(name))?;
        }
    }
    fs::write(root.join("DEBIAN/control"), control(&run("dpkg-query", &["-s", PACKAGE])?))?;
    let deb = p.old_package();
    run("dpkg-deb", &["-Zgzip", "--root-owner-group", "--build", dir, deb.to_str().context("Pfad")?])?;
    fs::remove_dir_all(&root)?;
    Ok(fs::remove_file(tar)?)
}

/// `control` aus der Auskunft von dpkg, das eigene Angaben ergänzt.
fn control(status: &str) -> String {
    let (mut out, mut skip) = (String::new(), false);
    for l in status.lines() {
        if !l.starts_with(' ') {
            skip = l.starts_with("Status:") || l.starts_with("Conffiles:");
        }
        if !skip {
            out += l;
            out.push('\n');
        }
    }
    out
}

/// Datenbank, Schlüssel und Zertifikat.
const DATA: [&str; 5] = ["bastion.db", "bastion.db-wal", "bastion.db-shm", "keys", "tls"];

/// Tauscht die Daten in `to` gegen die aus `from`. Was dort fehlt, fehlt danach auch hier.
fn replace_data(from: &Path, to: &Path) -> Result<()> {
    for name in DATA {
        let (a, b) = (from.join(name), to.join(name));
        match if b.is_dir() { fs::remove_dir_all(&b) } else { fs::remove_file(&b) } {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e).with_context(|| b.display().to_string()),
            _ => {}
        }
        if a.exists() {
            run("cp", &["-a", a.to_str().context("Pfad")?, b.to_str().context("Pfad")?])?;
        }
    }
    Ok(())
}

fn apt(deb: &Path, more: &[&str]) -> Result<()> {
    let fixed = ["install", "-y", "-q", "--reinstall", "--allow-downgrades", "--no-install-recommends"];
    let options = ["-o", "DPkg::Lock::Timeout=300", "-o", "Dpkg::Options::=--force-confdef", "-o", "Dpkg::Options::=--force-confold"];
    run("apt-get", &[&fixed[..], &options, more, &[deb.to_str().context("Pfad")?]].concat()).map(drop)
}

/// Wartet, bis sich der Server in dieser Version meldet und dann auch läuft.
fn wait(p: &Place, version: &str) -> Result<()> {
    let begun = Instant::now();
    while fs::read_to_string(p.alive()).ok().as_deref() != Some(version) {
        ensure!(begun.elapsed() < START, "Version {version} hat sich nach {} Sekunden nicht gemeldet", START.as_secs());
        // systemd startet einen abgestürzten Dienst immer wieder
        let restarts = run("systemctl", &["show", "-P", "NRestarts", PACKAGE])?;
        ensure!(restarts.parse().unwrap_or(0) < CRASHES, "Version {version} stürzt beim Start ab");
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(3));
    run("systemctl", &["is-active", PACKAGE]).map(drop).context("Der Dienst läuft nicht mehr")
}

/// Installiert und wartet auf den Start. Den Neustart löst das Paket aus.
fn switch(p: &Place, deb: &Path, version: &str) -> Result<()> {
    let _ = fs::remove_file(p.alive());
    apt(deb, &[])?;
    wait(p, version)
}

fn replace(p: &Place, data: &Path, new: &Uploaded) -> Result<()> {
    ensure!(sha256(&p.package())? == new.sha256, "Das Paket wurde nach dem Hochladen verändert");
    // Alles, was ohne Unterbrechung geht, zuerst
    apt(&p.package(), &["-s"]).context("Das Paket lässt sich nicht installieren")?;
    repack(p).context("Installiertes Paket aufheben")?;
    let stopped = || -> Result<()> {
        systemctl(&["stop", PACKAGE])?;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(p.old_data())?;
        replace_data(data, &p.old_data()).context("Daten aufheben")
    };
    if let Err(e) = stopped() {
        systemctl(&["start", PACKAGE])?;
        return Err(e.context("Nichts verändert"));
    }
    let Err(e) = switch(p, &p.package(), &new.version) else { return Ok(()) };
    println!("Neue Version läuft nicht, zurück zur alten: {e:#}");
    let back = || -> Result<()> {
        systemctl(&["stop", PACKAGE])?;
        replace_data(&p.old_data(), data).context("Daten zurückspielen")?;
        switch(p, &p.old_package(), crate::VERSION)
    };
    match back() {
        Ok(()) => Err(e.context(format!("Version {} läuft wieder, alle Daten sind da", crate::VERSION))),
        Err(b) => {
            let _ = systemctl(&["start", PACKAGE]);
            Err(e.context(format!("Auch der Weg zurück ist gescheitert ({b:#}). Altes Paket und Daten liegen in {}", p.0.display())))
        }
    }
}

/// `bastion-server install-update DATENVERZEICHNIS`
pub fn perform(mut args: impl Iterator<Item = String>) -> Result<()> {
    let data = PathBuf::from(args.next().context("Datenverzeichnis fehlt")?);
    let p = Place::new(&data);
    let new: Uploaded = Place::read(&p.details()).context("Kein Paket hochgeladen")?;
    let r = replace(&p, &data, &new);
    let message = r.as_ref().err().map(|e| format!("{e:#}")).unwrap_or_default();
    Place::write(&p.outcome(), &Outcome { ok: r.is_ok(), from: crate::VERSION.into(), to: new.version, time: now(), message })?;
    p.forget_upload();
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_without_state() {
        let status = "Package: bastion-server\nStatus: install ok installed\nVersion: 1\nConffiles:\n /etc/default/x 0123\nDescription: kurz\n lang\n .\n Ende\n";
        assert_eq!(control(status), "Package: bastion-server\nVersion: 1\nDescription: kurz\n lang\n .\n Ende\n");
    }

    #[test]
    fn data_there_and_back() {
        let root = std::env::temp_dir().join(format!("bastion-serverupdate-{}", std::process::id()));
        let (data, old) = (root.join("daten"), root.join("vorher"));
        fs::create_dir_all(data.join("keys")).unwrap();
        fs::create_dir_all(&old).unwrap();
        fs::write(data.join("bastion.db"), "alt").unwrap();
        fs::write(data.join("keys/repo.key"), "k").unwrap();
        replace_data(&data, &old).unwrap();
        fs::write(data.join("bastion.db"), "neu").unwrap();
        fs::write(data.join("bastion.db-wal"), "Rest der neuen Version").unwrap();
        fs::write(data.join("keys/noch.key"), "x").unwrap();
        replace_data(&old, &data).unwrap();
        assert_eq!(fs::read_to_string(data.join("bastion.db")).unwrap(), "alt");
        assert!(!data.join("bastion.db-wal").exists() && !data.join("keys/noch.key").exists() && data.join("keys/repo.key").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
