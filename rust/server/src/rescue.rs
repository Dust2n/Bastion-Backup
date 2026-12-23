//! Rettungssysteme: Stand, Paket zum Bauen auf einem anderen Rechner und
//! Hochladen des Ergebnisses.
//!
//! Zum Bauen braucht es Internet, das ein Backup-Server oft nicht hat. Das
//! Paket enthält Adresse und Fingerabdruck dieses Servers und baut auf jedem
//! Rechner mit Internet.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, Upload, download, fail, file, json};
use crate::service::copy;
use crate::ssh::quote;
use crate::state::Server;
use anyhow::{Context, Result, bail, ensure};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, ErrorKind, Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MANIFEST: &str = "bastion-rescue.json";
/// Ein hochgeladenes WinPE hat etwa 1 GB.
const MAX_UPLOAD: u64 = 8 << 30;

/// Eine Datei des Rettungssystems und woran sie zu erkennen ist.
struct Part {
    name: &'static str,
    required: bool,
    known: fn(&[u8]) -> bool,
}

struct Kind {
    /// Einstellung, in der steht, wann und womit es gebaut wurde.
    setting: &'static str,
    parts: &'static [Part],
}

const WINPE: Kind = Kind {
    setting: "rescue_built",
    parts: &[
        Part { name: "winpe.wim", required: true, known: |b| b.starts_with(b"MSWIM\0\0\0") },
        Part { name: "bastion-rescue-winpe.iso", required: true, known: iso },
        // Diese beiden braucht nur der Netzwerkstart
        Part { name: "winpe-bcd", required: false, known: |b| b.starts_with(b"regf") },
        Part { name: "winpe-boot.sdi", required: false, known: |b| b.starts_with(b"$SDI") },
    ],
};

const LINUX: Kind = Kind {
    setting: "rescue_linux_built",
    parts: &[
        Part { name: "linux-vmlinuz", required: true, known: |b| b.get(0x202..0x206) == Some(b"HdrS") },
        Part { name: "linux-initrd.img", required: true, known: initrd },
        Part { name: "bastion-rescue-linux.iso", required: false, known: iso },
    ],
};

fn iso(b: &[u8]) -> bool {
    b.get(0x8001..0x8006) == Some(b"CD001")
}

/// Mit zstd oder gzip gepackt oder ein Archiv ohne Kompression.
fn initrd(b: &[u8]) -> bool {
    b.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) || b.starts_with(&[0x1f, 0x8b]) || b.starts_with(b"070701")
}

fn has(s: &Server, dir: &str, names: &[&str]) -> bool {
    names.iter().all(|n| s.path(&[dir, n]).exists())
}

/// Ist das Rettungssystem vollständig genug für den Start über das Netz?
pub fn winpe_ready(s: &Server) -> bool {
    has(s, "rescue", &["winpe.wim", "winpe-bcd", "winpe-boot.sdi"]) && has(s, "pxe", &["wimboot"])
}

pub fn linux_ready(s: &Server) -> bool {
    has(s, "rescue", &["linux-vmlinuz", "linux-initrd.img"])
}

fn agent_version(s: &Server, platform: &str) -> Option<String> {
    fs::read_to_string(s.path(&["agents", platform, "VERSION"])).ok().map(|v| v.trim().to_owned())
}

pub fn status(s: &App, _: &Req, _: &User) -> Reply {
    let version = |p| agent_version(s, p).unwrap_or_default();
    let built = |k: &Kind| serde_json::from_str::<Value>(&s.db.setting(k.setting, "null")).unwrap_or_default();
    json(&json!({"winpe": has(s, "rescue", &["winpe.wim"]), "winpe_iso": has(s, "rescue", &["bastion-rescue-winpe.iso"]),
        "linux": linux_ready(s), "linux_iso": has(s, "rescue", &["bastion-rescue-linux.iso"]), "ipxe_efi": has(s, "pxe", &["ipxe.efi"]),
        "ipxe_bios": has(s, "pxe", &["undionly.kpxe"]), "wimboot": has(s, "pxe", &["wimboot"]), "pxe_enabled": crate::pxe::enabled(s),
        "can_build": false, "built": built(&WINPE), "linux_built": built(&LINUX), "drivers": s.path(&["rescue", "drivers"]).is_dir(),
        "data_dir": s.dir, "agent_win": version("windows-amd64"), "agent_linux": version("linux-amd64"), "server": s.public_url(),
        "fingerprint": s.fingerprint()}))
}

/// WinPE entsteht mit Werkzeugen, die es nur für Windows gibt.
pub const NO_BUILD: &str = "das WinPE-Rettungssystem lässt sich nur auf einem Windows-Server bauen";

pub fn build(_: &App, _: &Req, _: &User) -> Reply {
    fail(409, NO_BUILD)
}

pub fn fetch(s: &App, r: &Req, _: &User) -> Reply {
    match r.param("name") {
        name @ ("bastion-rescue-winpe.iso" | "bastion-rescue-linux.iso") => file(r, &s.path(&["rescue", name]), Some(name)),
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
    mode: u32,
    content: Content,
}

/// Zeilenenden für Windows.
fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn entries(s: &Server, windows: bool) -> Result<Vec<Entry>> {
    let platform = if windows { "windows-amd64" } else { "linux-amd64" };
    let version = agent_version(s, platform).with_context(|| format!("kein Agent unter agents/{platform} bereitgestellt"))?;
    let values = [("{SERVER}", s.public_url()), ("{FINGERPRINT}", s.fingerprint()), ("{AGENT}", version)];
    let fill = |t: &str, quote: fn(&str) -> String| values.iter().fold(t.to_owned(), |t, (k, v)| t.replace(k, &quote(v)));
    let text = |name, mode, t: String| Entry { name, mode, content: Content::Text(t.into_bytes()) };
    let from = |name, mode, p: PathBuf| Entry { name, mode, content: Content::File(p) };
    let scripts = std::env::current_exe()?.parent().context("Programm ohne Ordner")?.join("rescue");
    let agent = s.path(&["agents", platform]);
    let out = if windows {
        let powershell = |v: &str| format!("'{}'", v.replace('\'', "''"));
        vec![
            text("LIESMICH.txt", 0o644, crlf(&fill(include_str!("rescue/winpe-liesmich.txt"), str::to_owned))),
            text("bauen.cmd", 0o644, crlf(include_str!("rescue/winpe-bauen.cmd"))),
            // Ohne diese Kennung liest PowerShell keine Umlaute
            text("bauen.ps1", 0o644, format!("\u{feff}{}", crlf(&fill(include_str!("rescue/winpe-bauen.ps1"), powershell)))),
            from("build.ps1", 0o644, scripts.join("winpe/build.ps1")),
            from("winpe.jpg", 0o644, scripts.join("winpe/winpe.jpg")),
            from("bastion-agent.exe", 0o644, agent.join("bastion-agent.exe")),
            Entry { name: "treiber/", mode: 0o755, content: Content::Folder },
        ]
    } else {
        vec![
            text("LIESMICH.txt", 0o644, fill(include_str!("rescue/linux-liesmich.txt"), str::to_owned)),
            text("bauen.sh", 0o755, fill(include_str!("rescue/linux-bauen.sh"), quote)),
            from("build.sh", 0o755, scripts.join("linux/build.sh")),
            from("bastion-agent", 0o755, agent.join("bastion-agent")),
        ]
    };
    for e in &out {
        if let Content::File(p) = &e.content {
            ensure!(p.is_file(), "{} fehlt auf dem Server ({})", e.name, p.display());
        }
    }
    Ok(out)
}

/// Inhalt und Größe eines Eintrags.
fn open(c: Content) -> Result<(Box<dyn Read>, u64)> {
    Ok(match c {
        Content::Text(b) => {
            let n = b.len() as u64;
            (Box::new(Cursor::new(b)), n)
        }
        Content::File(p) => {
            let f = File::open(&p).with_context(|| p.display().to_string())?;
            let n = f.metadata()?.len();
            (Box::new(f), n)
        }
        Content::Folder => (Box::new(std::io::empty()), 0),
    })
}

fn pack_zip(w: &mut dyn Write, dir: &str, entries: Vec<Entry>) -> Result<()> {
    let mut z = zip::ZipWriter::new_stream(w);
    for e in entries {
        let name = format!("{dir}/{}", e.name);
        let options = zip::write::SimpleFileOptions::default().unix_permissions(e.mode);
        if matches!(e.content, Content::Folder) {
            z.add_directory(name, options)?;
            continue;
        }
        z.start_file(name, options)?;
        std::io::copy(&mut open(e.content)?.0, &mut z)?;
    }
    z.finish()?;
    Ok(())
}

fn pack_tar(w: &mut dyn Write, dir: &str, entries: Vec<Entry>) -> Result<()> {
    let mut t = tar::Builder::new(GzEncoder::new(w, Compression::default()));
    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_secs();
    for e in entries {
        let (data, size) = open(e.content)?;
        let mut h = tar::Header::new_gnu();
        h.set_mode(e.mode);
        h.set_size(size);
        h.set_mtime(time);
        t.append_data(&mut h, format!("{dir}/{}", e.name), data.take(size))?;
    }
    t.into_inner()?.finish()?;
    Ok(())
}

pub fn kit(s: &App, r: &Req, u: &User) -> Reply {
    let windows = match r.param("kind") {
        "winpe" => true,
        "linux" => false,
        _ => return fail(400, "unbekanntes Rettungssystem"),
    };
    let entries = entries(s, windows).code(400)?;
    let dir = if windows { "bastion-rescue-kit-winpe" } else { "bastion-rescue-kit-linux" };
    let name = format!("{dir}.{}", if windows { "zip" } else { "tar.gz" });
    s.db.audit(&u.name, "rescue_kit", &name);
    let pack = if windows { pack_zip } else { pack_tar };
    download(&name, None, "Build-Paket".into(), move |w| pack(w, dir, entries))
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
    let kind = match &*m.kind {
        "winpe" => WINPE,
        "linux" => LINUX,
        k => bail!("unbekanntes Rettungssystem \"{k}\""),
    };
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
    let (found, gone): (Vec<_>, Vec<_>) = kind.parts.iter().partition(|p| dir.join(p.name).exists());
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
    s.db.set_setting(kind.setting, &built.to_string())?;
    notes.insert(0, format!("Rettungssystem bereitgestellt: {}", found.iter().map(|p| p.name).collect::<Vec<_>>().join(", ")));
    Ok((m, notes.join(" · ")))
}

/// Holt nur die bekannten Dateien heraus, egal in welchem Ordner sie liegen.
fn unpack(archive: &Path, dir: &Path) -> Result<()> {
    let write = |path: &str, data: &mut dyn Read| -> Result<()> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or("");
        if name != MANIFEST && !WINPE.parts.iter().chain(LINUX.parts).any(|p| p.name == name) {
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
