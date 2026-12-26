//! Freigaben eines NAS als Speicherort. Der Server hängt sie selbst über den
//! Linux-Kern ein und braucht dafür weder `cifs-utils` noch `nfs-common`.

use crate::state::lock;
use anyhow::{Context, Result, anyhow, bail, ensure};
use rustix::io::Errno;
use rustix::mount::{MountFlags, UnmountFlags, mount, unmount};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, DirBuilder};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Je Ordner die Sperre und der letzte Fehlschlag.
type Tries = HashMap<PathBuf, Arc<Mutex<Option<(Instant, String)>>>>;
static TRIES: LazyLock<Mutex<Tries>> = LazyLock::new(Mutex::default);

#[derive(Debug, PartialEq, Clone)]
pub enum Share {
    Smb { host: String, name: String, dir: String },
    Nfs { host: String, path: String },
}

#[derive(Default, Clone)]
pub struct Login {
    pub user: String,
    pub password: String,
}

impl Share {
    pub fn parse(kind: &str, address: &str) -> Result<Self> {
        ensure!(!address.chars().any(char::is_control), "Die Adresse enthält ungültige Zeichen");
        if kind == "nfs" {
            const HELP: &str = "Bitte so angeben: nas01:/volume1/backup";
            let (host, path) = address.trim().split_once(":/").context(HELP)?;
            ensure!(!host.is_empty() && !host.contains('/'), HELP);
            return Ok(Self::Nfs { host: host.trim_matches(['[', ']']).into(), path: format!("/{}", path.trim_end_matches('/')) });
        }
        const HELP: &str = "Bitte so angeben: \\\\nas01\\backup";
        let a = address.trim().replace('\\', "/");
        let a = a.strip_prefix("smb:").unwrap_or(&a).strip_prefix("//").context(HELP)?;
        let mut parts = a.split('/').filter(|p| !p.is_empty());
        let (Some(host), Some(name)) = (parts.next(), parts.next()) else { bail!(HELP) };
        let dir: Vec<_> = parts.collect();
        ensure!(!dir.contains(&".."), HELP);
        Ok(Self::Smb { host: host.into(), name: name.into(), dir: dir.join("/") })
    }

    /// Dieselbe Freigabe hat immer dieselbe Schreibweise.
    pub fn address(&self) -> String {
        match self {
            Self::Smb { host, name, dir } if dir.is_empty() => format!("\\\\{host}\\{name}"),
            Self::Smb { host, name, dir } => format!("\\\\{host}\\{name}\\{}", dir.replace('/', "\\")),
            Self::Nfs { host, path } => format!("{host}:{path}"),
        }
    }

    /// Adresse des NAS und die eigene, mit der es zu erreichen ist.
    fn reach(&self) -> Result<(SocketAddr, SocketAddr)> {
        let (host, port) = match self {
            Self::Smb { host, .. } => (host, 445),
            Self::Nfs { host, .. } => (host, 2049),
        };
        let all = (&**host, port)
            .to_socket_addrs()
            .with_context(|| format!("Der Name {host} ist nicht bekannt. Stattdessen die IP-Adresse eintragen"))?;
        let mut last = anyhow!("keine Adresse");
        for a in all {
            match TcpStream::connect_timeout(&a, Duration::from_secs(5)) {
                Ok(c) => return Ok((a, c.local_addr()?)),
                Err(e) => last = e.into(),
            }
        }
        Err(last.context(format!("{host} antwortet nicht auf Port {port}. Ist das NAS eingeschaltet und die Freigabe aktiv?")))
    }

    /// Hängt die Freigabe in `dir` ein, wenn sie dort noch nicht hängt.
    pub fn connect(&self, login: &Login, dir: &Path) -> Result<()> {
        once(dir, || self.attach(login, dir))
    }

    fn attach(&self, login: &Login, dir: &Path) -> Result<()> {
        let (nas, own) = self.reach()?;
        DirBuilder::new().recursive(true).mode(0o700).create(dir).with_context(|| dir.display().to_string())?;
        let flags = MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC;
        let try_mount = |source: &str, kind: &str, options: &str| -> Result<(), Errno> {
            let options = CString::new(options).map_err(|_| Errno::INVAL)?;
            mount(source, dir, kind, flags, Some(&*options))
        };
        let r = match self {
            Self::Smb { host, name, dir } => {
                let source = format!("//{host}/{name}{}{dir}", if dir.is_empty() { "" } else { "/" });
                try_mount(&source, "cifs", &smb_options(nas, host, name, dir, login))
            }
            Self::Nfs { .. } => {
                let source = self.address();
                let (ip, own) = (nas.ip(), own.ip());
                let new = |v: &str| {
                    try_mount(&source, "nfs", &format!("vers={v},addr={ip},clientaddr={own},proto=tcp,hard,timeo=600,retrans=2,sec=sys"))
                };
                // Ohne Sperren über das Netz, dafür bräuchte es einen eigenen Dienst
                let old = || {
                    try_mount(&source, "nfs", &format!("vers=3,addr={ip},proto=tcp,mountproto=tcp,hard,timeo=600,retrans=2,sec=sys,nolock"))
                };
                new("4.2").or_else(|e| {
                    new("4.1").or_else(|_| new("4.0")).or_else(|_| old()).map_err(|last| if e == Errno::PROTONOSUPPORT { last } else { e })
                })
            }
        };
        r.map_err(|e| self.explain(e)).with_context(|| self.address())
    }

    fn explain(&self, e: Errno) -> anyhow::Error {
        let smb = matches!(self, Self::Smb { .. });
        let text = match e {
            Errno::ACCESS | Errno::KEYEXPIRED | Errno::KEYREJECTED | Errno::NOKEY if smb => {
                "Benutzer oder Passwort falsch, oder dieser Benutzer darf nicht auf die Freigabe"
            }
            Errno::ACCESS => "Das NAS lehnt ab. Den Pfad prüfen und in den NFS-Einstellungen die IP-Adresse des Servers freigeben",
            Errno::NOENT | Errno::NXIO => "Diese Freigabe gibt es auf dem NAS nicht",
            Errno::PERM => {
                "Der Server darf keine Freigaben einhängen. Läuft er in einem Container, die Freigabe dort als Ordner bereitstellen und „Ordner“ wählen"
            }
            Errno::NODEV => "Dem Linux-Kern fehlt die Unterstützung dafür",
            Errno::OPNOTSUPP | Errno::PROTONOSUPPORT => {
                "Das NAS spricht nur ein zu altes Protokoll. Mindestens SMB 2.1 oder NFS 3 einschalten"
            }
            Errno::HOSTDOWN | Errno::HOSTUNREACH | Errno::TIMEDOUT | Errno::CONNREFUSED => "Das NAS antwortet nicht",
            _ => return anyhow!("Einhängen fehlgeschlagen: {}", std::io::Error::from(e)),
        };
        anyhow!("{text} ({})", e.raw_os_error())
    }
}

/// Ein Komma trennt die Angaben, in einem Wert steht es doppelt.
fn smb_options(nas: SocketAddr, host: &str, name: &str, dir: &str, login: &Login) -> String {
    let safe = |v: &str| v.replace(',', ",,");
    let (domain, user) = login.user.split_once('\\').unwrap_or(("", &login.user));
    let user = if user.is_empty() { "guest" } else { user };
    let mut o = format!("ip={},unc=\\\\{}\\{}", nas.ip(), safe(host), safe(name));
    if !dir.is_empty() {
        o += &format!(",prefixpath={}", safe(dir));
    }
    if !domain.is_empty() {
        o += &format!(",domain={}", safe(domain));
    }
    o + &format!(",user={},pass={},uid=0,gid=0,file_mode=0600,dir_mode=0700", safe(user), safe(&login.password))
}

/// Führt `attach` aus, wenn in `dir` noch nichts hängt.
pub fn once(dir: &Path, attach: impl FnOnce() -> Result<()>) -> Result<()> {
    // Zwei gleichzeitig würden sie doppelt einhängen. Jede Freigabe hat ihre
    // eigene Sperre, sonst hielte ein stummes NAS auch die anderen auf.
    let one = lock(&TRIES).entry(dir.to_owned()).or_default().clone();
    let mut last = lock(&one);
    if mounted(dir)? {
        return Ok(());
    }
    // Ein NAS, das aus ist, hielte sonst jeden Abruf der Oberfläche auf
    if let Some((_, text)) = last.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(20)) {
        bail!("{text}");
    }
    let r = attach();
    *last = r.as_ref().err().map(|e| (Instant::now(), format!("{e:#}")));
    r
}

/// Hängt in `dir` etwas? Fragt nur den Kern, nicht das NAS.
fn mounted(dir: &Path) -> Result<bool> {
    let all = fs::read_to_string("/proc/self/mountinfo")?;
    Ok(all.lines().any(|l| l.split(' ').nth(4).is_some_and(|at| Path::new(at) == dir)))
}

/// Löst die Freigabe. Was noch läuft, darf zu Ende schreiben. Der leere
/// Ordner verschwindet, ein voller bleibt: Er wäre nicht mehr eingehängt.
pub fn disconnect(dir: &Path) {
    let _ = unmount(dir, UnmountFlags::DETACH);
    let _ = fs::remove_dir(dir);
    lock(&TRIES).remove(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let smb = |a: &str| Share::parse("smb", a).map(|s| s.address()).ok();
        for a in ["\\\\nas01\\backup", "//nas01/backup/", "smb://nas01/backup"] {
            assert_eq!(smb(a).as_deref(), Some("\\\\nas01\\backup"), "{a}");
        }
        assert_eq!(smb("\\\\192.0.2.10\\Daten\\Bastion\\Server 1").as_deref(), Some("\\\\192.0.2.10\\Daten\\Bastion\\Server 1"));
        for a in ["", "nas01", "\\\\nas01", "/mnt/backup", "//nas01/x/../y", "//nas01/x\n"] {
            assert_eq!(smb(a), None, "{a}");
        }
        let nfs = |a: &str| Share::parse("nfs", a).map(|s| s.address()).ok();
        assert_eq!(nfs("nas01:/volume1/backup/").as_deref(), Some("nas01:/volume1/backup"));
        for a in ["nas01", "/volume1", ":/x", "//nas01/backup"] {
            assert_eq!(nfs(a), None, "{a}");
        }
    }

    #[test]
    fn options() {
        let login = Login { user: "FIRMA\\sicherung".into(), password: "a,b=c".into() };
        let o = smb_options("192.0.2.10:445".parse().unwrap(), "nas01", "backup", "", &login);
        assert_eq!(
            o,
            "ip=192.0.2.10,unc=\\\\nas01\\backup,domain=FIRMA,user=sicherung,pass=a,,b=c,uid=0,gid=0,file_mode=0600,dir_mode=0700"
        );
    }
}
