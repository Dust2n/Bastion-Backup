//! Rettungssysteme: Stand, Download und Bau.
//!
//! Das Medium auf Linux-Basis liegt dem Server-Paket fertig bei. Adresse und
//! Fingerabdruck trägt der Server beim Herunterladen ein.
//!
//! WinPE darf nur auf einem Windows-PC entstehen. Dafür gibt es ein Paket zum
//! Bauen, das Ergebnis lädt man hier hoch.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, Upload, download, fail, file, json, piece};
use crate::service::copy;
use crate::state::Server;
use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "bastion-rescue.json";
/// Ein hochgeladenes WinPE hat etwa 1 GB.
const MAX_UPLOAD: u64 = 8 << 30;

/// Eine Datei des Rettungssystems und woran sie zu erkennen ist.
struct Part {
    name: &'static str,
    required: bool,
    known: fn(&[u8]) -> bool,
}

const WINPE: [Part; 4] = [
    Part { name: "winpe.wim", required: true, known: |b| b.starts_with(b"MSWIM\0\0\0") },
    Part { name: WINPE_ISO, required: true, known: |b| b.get(0x8001..0x8006) == Some(b"CD001") },
    // Diese beiden braucht nur der Netzwerkstart
    Part { name: "winpe-bcd", required: false, known: |b| b.starts_with(b"regf") },
    Part { name: "winpe-boot.sdi", required: false, known: |b| b.starts_with(b"$SDI") },
];
const WINPE_ISO: &str = "bastion-rescue-winpe.iso";
/// Einstellung, in der steht, wann und womit das WinPE gebaut wurde.
const WINPE_BUILT: &str = "rescue_built";

const LINUX_ISO: &str = "bastion-rescue-linux.iso";
const KERNEL: &str = "linux-vmlinuz";
const INITRD: &str = "linux-initrd.img";
/// Steht im Startmenü der ISO dort, wo Adresse und Fingerabdruck hingehören.
const PLACEHOLDER: &str = "@BASTION@";

/// Wo die Dateien in der beiliegenden ISO liegen, je Anfang und Länge.
#[derive(Deserialize)]
struct Medium {
    agent: String,
    built: i64,
    config: (u64, u64),
    kernel: (u64, u64),
    initrd: (u64, u64),
}

/// Ordner neben dem Programm.
fn supplied(sub: &str) -> Result<PathBuf> {
    Ok(std::env::current_exe()?.parent().context("Programm ohne Ordner")?.join("rescue").join(sub))
}

fn medium() -> Option<(PathBuf, Medium)> {
    let dir = supplied("linux").ok()?;
    let iso = dir.join(LINUX_ISO);
    let m = serde_json::from_slice(&fs::read(dir.join("medium.json")).ok()?).ok()?;
    iso.is_file().then_some((iso, m))
}

/// Ohne eingestellte Adresse zählt die, unter der der Browser den Server
/// erreicht: Den Rechnernamen kennt ein Netz ohne DNS nicht.
fn reachable(s: &Server, r: &Req) -> String {
    let local = ["localhost", "127.", "[::1]"].iter().any(|l| r.host.starts_with(l));
    if s.db.setting("public_url", "").is_empty() && r.tls && !local && !r.host.is_empty() {
        format!("https://{}", r.host)
    } else {
        s.public_url()
    }
}

/// Die ISO mit Adresse und Fingerabdruck dieses Servers.
fn linux_iso(s: &Server, r: &Req) -> Reply {
    let (iso, m) = medium().context("Das Rettungssystem fehlt im Server-Paket").code(404)?;
    let (at, len) = m.config;
    let mut f = File::open(&iso)?;
    f.seek(std::io::SeekFrom::Start(at))?;
    let mut old = String::new();
    f.take(len).read_to_string(&mut old)?;
    let new = config(&old, &reachable(s, r), &s.fingerprint()).code(400)?;
    piece(r, &iso, None, (at, new), Some(&versioned(LINUX_ISO, &m.agent)))
}

/// Das Startmenü in derselben Länge.
fn config(old: &str, server: &str, fingerprint: &str) -> Result<Vec<u8>> {
    let plain = |c: char| c.is_ascii_alphanumeric() || ":/.-_[]".contains(c);
    ensure!(server.chars().all(plain), "Die Adresse {server} enthält Zeichen, die das Rettungssystem nicht versteht");
    ensure!(old.contains(PLACEHOLDER), "Startmenü des Rettungssystems nicht erkannt");
    let mut new = old.trim_end().replace(PLACEHOLDER, &format!("bastion.server={server} bastion.fp={fingerprint}")).into_bytes();
    ensure!(new.len() <= old.len(), "Adresse zu lang");
    new.resize(old.len(), b'\n');
    Ok(new)
}

/// Eine Datei der Rettungssysteme, für Agents und den Netzwerkstart.
pub fn part(s: &Server, r: &Req, name: &str) -> Reply {
    let linux = |p: fn(&Medium) -> (u64, u64)| match medium() {
        Some((iso, m)) => piece(r, &iso, Some(p(&m)), (0, vec![]), None),
        None => fail(404, "Das Rettungssystem fehlt im Server-Paket"),
    };
    match name {
        LINUX_ISO => linux_iso(s, r),
        KERNEL => linux(|m| m.kernel),
        INITRD => linux(|m| m.initrd),
        _ if WINPE.iter().any(|p| p.name == name) => file(r, &s.path(&["rescue", name]), None),
        _ => fail(404, "unbekannte Datei"),
    }
}

/// Bis 0.8.0+rc12 lagen selbst gebaute Medien auf Linux-Basis im Datenordner.
pub fn tidy(s: &Server) {
    if medium().is_some() {
        for n in [LINUX_ISO, KERNEL, INITRD] {
            let _ = fs::remove_file(s.path(&["rescue", n]));
        }
    }
}

fn has(s: &Server, dir: &str, names: &[&str]) -> bool {
    names.iter().all(|n| s.path(&[dir, n]).exists())
}

/// Ist das Rettungssystem vollständig genug für den Start über das Netz?
pub fn winpe_ready(s: &Server) -> bool {
    has(s, "rescue", &["winpe.wim", "winpe-bcd", "winpe-boot.sdi"]) && has(s, "pxe", &["wimboot"])
}

pub fn linux_ready() -> bool {
    medium().is_some()
}

fn agent_version(s: &Server, platform: &str) -> Option<String> {
    fs::read_to_string(s.path(&["agents", platform, "VERSION"])).ok().map(|v| v.trim().to_owned())
}

fn winpe_built(s: &Server) -> Value {
    serde_json::from_str(&s.db.setting(WINPE_BUILT, "null")).unwrap_or_default()
}

/// Name beim Herunterladen, zum Beispiel `bastion-rescue-linux-1.2.3.iso`.
fn versioned(iso: &str, version: &str) -> String {
    if version.is_empty() { iso.into() } else { format!("{}-{version}.iso", iso.trim_end_matches(".iso")) }
}

pub fn status(s: &App, r: &Req, _: &User) -> Reply {
    let version = |p| agent_version(s, p).unwrap_or_default();
    let linux = medium().map(|(_, m)| json!({"time": m.built, "agent": m.agent}));
    json(&json!({"winpe": has(s, "rescue", &["winpe.wim"]), "winpe_iso": has(s, "rescue", &[WINPE_ISO]),
        "linux": linux.is_some(), "linux_iso": linux.is_some(), "ipxe_efi": has(s, "pxe", &["ipxe.efi"]),
        "ipxe_bios": has(s, "pxe", &["undionly.kpxe"]), "wimboot": has(s, "pxe", &["wimboot"]), "pxe_enabled": crate::pxe::enabled(s),
        "can_build": false, "built": winpe_built(s), "linux_built": linux, "drivers": s.path(&["rescue", "drivers"]).is_dir(),
        "data_dir": s.dir, "agent_win": version("windows-amd64"), "agent_linux": version("linux-amd64"), "server": s.public_url(), "linux_server": reachable(s, r),
        "fingerprint": s.fingerprint()}))
}

/// WinPE entsteht mit Werkzeugen, die es nur für Windows gibt.
pub const NO_BUILD: &str = "das WinPE-Rettungssystem lässt sich nur auf einem Windows-Server bauen";

pub fn build(_: &App, _: &Req, _: &User) -> Reply {
    fail(409, NO_BUILD)
}

pub fn fetch(s: &App, r: &Req, _: &User) -> Reply {
    match r.param("name") {
        WINPE_ISO => {
            let version = winpe_built(s)["agent"].as_str().unwrap_or("").to_owned();
            file(r, &s.path(&["rescue", WINPE_ISO]), Some(&versioned(WINPE_ISO, &version)))
        }
        LINUX_ISO => linux_iso(s, r),
        _ => fail(404, "unbekannte Datei"),
    }
}

// ---------- Paket zum Bauen ----------

enum Content {
    Text(Vec<u8>),
    File(PathBuf),
    Folder,
}

struct Entry {
    name: &'static str,
    content: Content,
}

/// Zeilenenden für Windows.
fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn entries(s: &Server) -> Result<Vec<Entry>> {
    const PLATFORM: &str = "windows-amd64";
    let version = agent_version(s, PLATFORM).with_context(|| format!("kein Agent unter agents/{PLATFORM} bereitgestellt"))?;
    let values = [("{SERVER}", s.public_url()), ("{FINGERPRINT}", s.fingerprint()), ("{AGENT}", version)];
    let fill = |t: &str, quote: fn(&str) -> String| values.iter().fold(t.to_owned(), |t, (k, v)| t.replace(k, &quote(v)));
    let powershell = |v: &str| format!("'{}'", v.replace('\'', "''"));
    let text = |name, t: String| Entry { name, content: Content::Text(t.into_bytes()) };
    let from = |name, p: PathBuf| Entry { name, content: Content::File(p) };
    let scripts = supplied("winpe")?;
    let out = vec![
        text("LIESMICH.txt", crlf(&fill(include_str!("rescue/winpe-liesmich.txt"), str::to_owned))),
        text("bauen.cmd", crlf(include_str!("rescue/winpe-bauen.cmd"))),
        // Ohne diese Kennung liest PowerShell keine Umlaute
        text("bauen.ps1", format!("\u{feff}{}", crlf(&fill(include_str!("rescue/winpe-bauen.ps1"), powershell)))),
        from("build.ps1", scripts.join("build.ps1")),
        from("winpe.jpg", scripts.join("winpe.jpg")),
        from("bastion-agent.exe", s.path(&["agents", PLATFORM, "bastion-agent.exe"])),
        Entry { name: "treiber/", content: Content::Folder },
    ];
    for e in &out {
        if let Content::File(p) = &e.content {
            ensure!(p.is_file(), "{} fehlt auf dem Server ({})", e.name, p.display());
        }
    }
    Ok(out)
}

fn pack(w: &mut dyn Write, dir: &str, entries: Vec<Entry>) -> Result<()> {
    let mut z = zip::ZipWriter::new_stream(w);
    for e in entries {
        let name = format!("{dir}/{}", e.name);
        let options = zip::write::SimpleFileOptions::default();
        match e.content {
            Content::Folder => z.add_directory(name, options)?,
            Content::Text(b) => {
                z.start_file(name, options)?;
                z.write_all(&b)?;
            }
            Content::File(p) => {
                z.start_file(name, options)?;
                std::io::copy(&mut File::open(&p).with_context(|| p.display().to_string())?, &mut z)?;
            }
        }
    }
    z.finish()?;
    Ok(())
}

pub fn kit(s: &App, r: &Req, u: &User) -> Reply {
    const DIR: &str = "bastion-rescue-kit-winpe";
    if r.param("kind") != "winpe" {
        return fail(400, "unbekanntes Rettungssystem");
    }
    let (entries, name) = (entries(s).code(400)?, format!("{DIR}.zip"));
    s.db.audit(&u.name, "rescue_kit", &name);
    download(&name, None, "Build-Paket".into(), move |w| pack(w, DIR, entries))
}

// ---------- Hochladen ----------

/// Ordner, der am Ende verschwindet.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn upload(s: &App, _: &Req, u: &User, body: Upload) -> Reply {
    let dir = Temp(s.path(&["cache", &format!("rescue-upload-{}", crate::auth::agent_id()?)]));
    fs::create_dir(&dir.0)?;
    let archive = dir.0.join("upload");
    let mut f = File::create(&archive)?;
    let n = std::io::copy(&mut body.take(MAX_UPLOAD + 1), &mut f).context("Upload abgebrochen").code(400)?;
    if n > MAX_UPLOAD {
        return fail(413, "Upload zu groß");
    }
    drop(f);
    match install(s, &archive, &dir.0.join("x")) {
        Ok((m, text)) => {
            s.db.audit(&u.name, "rescue_upload", &format!("{}, Agent {}, gebaut {}", m.kind, m.agent, m.built));
            json(&json!({"ok": text, "kind": m.kind}))
        }
        Err(e) => {
            s.db.audit(&u.name, "rescue_upload", &format!("abgelehnt: {e:#}"));
            Err(e).code(400)
        }
    }
}

/// Beschreibung, die das Paket dem Ergebnis beilegt.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Manifest {
    kind: String,
    server: String,
    fingerprint: String,
    agent: String,
    built: String,
    drivers: bool,
}

fn install(s: &Server, archive: &Path, dir: &Path) -> Result<(Manifest, String)> {
    fs::create_dir_all(dir)?;
    unpack(archive, dir)?;
    let text = fs::read(dir.join(MANIFEST)).ok().with_context(|| {
        format!("keine Datei aus einem Bastion-Build-Paket ({MANIFEST} fehlt): das Build-Paket hier herunterladen und damit bauen")
    })?;
    let m: Manifest = serde_json::from_slice(&text).with_context(|| format!("{MANIFEST} ungültig"))?;
    ensure!(m.kind != "linux", "Das Rettungssystem für Windows und Linux liegt dem Server bei und muss nicht mehr gebaut werden");
    ensure!(m.kind == "winpe", "unbekanntes Rettungssystem \"{}\"", m.kind);
    ensure!(
        m.fingerprint.eq_ignore_ascii_case(&s.fingerprint()),
        "das Rettungssystem wurde für einen anderen Bastion-Server gebaut (anderes Zertifikat): das Build-Paket dieses Servers verwenden"
    );
    let mut notes = vec![];
    if m.server != s.public_url() {
        notes.push(format!(
            "Achtung: gebaut für die Server-Adresse {}, eingestellt ist jetzt {}. Mit dem aktuellen Build-Paket neu bauen",
            m.server,
            s.public_url()
        ));
    }
    let (found, gone): (Vec<_>, Vec<_>) = WINPE.iter().partition(|p| dir.join(p.name).exists());
    if let Some(p) = gone.iter().find(|p| p.required) {
        bail!("{} fehlt im Upload", p.name);
    }
    for p in &found {
        let mut f = File::open(dir.join(p.name))?;
        let size = f.metadata()?.len();
        ensure!(size >= 1 << 20 || p.name == "winpe-bcd", "{} ist unvollständig ({size} Bytes)", p.name);
        let mut head = vec![];
        Read::by_ref(&mut f).take(0x8010).read_to_end(&mut head)?;
        ensure!((p.known)(&head), "{} hat nicht das erwartete Format", p.name);
    }
    // Erst alles neben die alten Dateien legen, dann tauschen
    let new = |name: &str| s.path(&["rescue", &format!("{name}.new")]);
    for p in &found {
        let (from, to) = (dir.join(p.name), new(p.name));
        if fs::rename(&from, &to).is_err() {
            copy(&from, &to, 0o644)?;
        }
        fs::set_permissions(&to, fs::Permissions::from_mode(0o644))?;
    }
    for p in &found {
        fs::rename(new(p.name), s.path(&["rescue", p.name])).with_context(|| format!("{} veröffentlichen", p.name))?;
    }
    for p in gone {
        if fs::remove_file(s.path(&["rescue", p.name])).is_ok() {
            notes.push(format!("{} entfernt (nicht im Upload, gehörte zum alten Stand)", p.name));
        }
    }
    let time = m.built.parse::<jiff::Timestamp>().map_or_else(|_| now(), jiff::Timestamp::as_second);
    let built = json!({"time": time, "agent": m.agent, "source": "upload", "built": m.built, "drivers": m.drivers});
    s.db.set_setting(WINPE_BUILT, &built.to_string())?;
    notes.insert(0, format!("Rettungssystem bereitgestellt: {}", found.iter().map(|p| p.name).collect::<Vec<_>>().join(", ")));
    Ok((m, notes.join(" · ")))
}

/// Holt nur die bekannten Dateien heraus, egal in welchem Ordner sie liegen.
fn unpack(archive: &Path, dir: &Path) -> Result<()> {
    let write = |path: &str, data: &mut dyn Read| -> Result<()> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or("");
        if name != MANIFEST && !WINPE.iter().any(|p| p.name == name) {
            return Ok(());
        }
        let mut f = OpenOptions::new().write(true).create_new(true).open(dir.join(name)).map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => anyhow::anyhow!("{name} ist mehrfach im Upload"),
            _ => e.into(),
        })?;
        let n = std::io::copy(&mut data.take(MAX_UPLOAD + 1), &mut f).with_context(|| format!("{name} entpacken"))?;
        ensure!(n <= MAX_UPLOAD, "{name} ist zu groß");
        Ok(())
    };
    let mut f = File::open(archive)?;
    let mut head = vec![];
    Read::by_ref(&mut f).take(4).read_to_end(&mut head)?;
    f.rewind()?;
    if head == b"PK\x03\x04" {
        let mut z = zip::ZipArchive::new(f).context("ZIP-Datei beschädigt")?;
        for i in 0..z.len() {
            let mut e = z.by_index(i).context("ZIP-Datei beschädigt")?;
            if e.is_file() {
                {
                    let name = e.name().context("ZIP-Datei beschädigt")?.into_owned();
                    write(&name, &mut e)?;
                };
            }
        }
    } else if head.starts_with(&[0x1f, 0x8b]) {
        for e in tar::Archive::new(GzDecoder::new(f)).entries()? {
            let mut e = e.context("Archiv beschädigt")?;
            if e.header().entry_type().is_file() {
                {
                    let name = e.path()?.to_string_lossy().into_owned();
                    write(&name, &mut e)?;
                };
            }
        }
    } else {
        bail!("erwartet wird die ZIP- oder tar.gz-Datei aus dem Build-Paket");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_in_boot_menu() {
        let old = format!("{:<200}", "linux /boot/vmlinuz quiet @BASTION@\ninitrd /boot/initrd.img");
        let new = String::from_utf8(config(&old, "https://192.0.2.10:8443", "ab12").unwrap()).unwrap();
        assert_eq!(new.len(), 200);
        assert_eq!(
            new.trim_end(),
            "linux /boot/vmlinuz quiet bastion.server=https://192.0.2.10:8443 bastion.fp=ab12\ninitrd /boot/initrd.img"
        );
        config(&old, "https://[2001:db8::1]:8443", "ab12").unwrap();
        for bad in ["https://a b", "https://a;reboot", "https://$x", &format!("https://{}", "a".repeat(200))] {
            assert!(config(&old, bad, "ab12").is_err(), "{bad}");
        }
        assert!(config("anderes Menü", "https://a", "ab12").is_err());
    }
}
