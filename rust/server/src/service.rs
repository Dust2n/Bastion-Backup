//! Den Server als Dienst einrichten und aktualisieren.
//!
//! `bastion-server update -from ORDNER` spielt ein entpacktes Release ein: je
//! Plattform ein Ordner (`linux-amd64`, …) mit `bastion-server`,
//! `bastion-agent` und `VERSION`, dazu `rescue` und die Anleitungen.

use crate::state::Server;
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;
use std::fs::{self, File};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const UNIT: &str = "/etc/systemd/system/bastion-server.service";
/// So sucht auch systemd: zuerst die eigene, dann die des Pakets.
const UNITS: [&str; 3] = [UNIT, "/usr/lib/systemd/system/bastion-server.service", "/lib/systemd/system/bastion-server.service"];

pub fn systemctl(args: &[&str]) -> Result<()> {
    let out = Command::new("systemctl").args(args).output().context("systemctl")?;
    ensure!(out.status.success(), "systemctl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

pub fn install(args: &[String]) -> Result<()> {
    let quote = |a: &str| if a.contains(' ') { format!("\"{a}\"") } else { a.to_owned() };
    let exe = std::env::current_exe()?;
    let line = std::iter::once(quote(&exe.to_string_lossy())).chain(args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ");
    let unit = format!(
        "[Unit]\nDescription=Bastion Backup Server\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nExecStart={line}\nRestart=always\nRestartSec=5\nLimitNOFILE=65536\nEnvironment=MALLOC_ARENA_MAX=2\n\n[Install]\nWantedBy=multi-user.target\n"
    );
    fs::write(UNIT, unit).context(UNIT)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "bastion-server"])?;
    println!("Dienst eingerichtet und gestartet.");
    Ok(())
}

/// Trennt an Leerzeichen, außer in Anführungszeichen.
fn words(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (vec![], None::<String>, false);
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => out.extend(cur.take()),
            c => cur.get_or_insert_default().push(c),
        }
    }
    out.extend(cur);
    out
}

/// Programm und Datenordner aus der Unit. Variablen kommen aus
/// `Environment=` und den genannten Dateien, die gehen vor.
fn parse(unit: &str, read: impl Fn(&str) -> String) -> (Option<String>, Option<String>) {
    let (mut env, mut files, mut exec) = (HashMap::new(), vec![], vec![]);
    for line in unit.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("Environment=") {
            env.extend(words(v).iter().filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())));
        } else if let Some(v) = line.strip_prefix("EnvironmentFile=") {
            files.push(v.trim_start_matches('-').to_owned());
        } else if let Some(v) = line.strip_prefix("ExecStart=")
            && exec.is_empty()
        {
            exec = words(v);
        }
    }
    for f in files {
        for (k, v) in read(&f).lines().map(str::trim).filter(|l| !l.starts_with(['#', ';'])).filter_map(|l| l.split_once('=')) {
            let v = v.trim();
            let bare = ['"', '\''].iter().find_map(|q| v.strip_prefix(*q)?.strip_suffix(*q)).unwrap_or(v);
            env.insert(k.trim().to_owned(), bare.to_owned());
        }
    }
    let expand = |s: &String| env.iter().fold(s.clone(), |s, (k, v)| s.replace(&format!("${{{k}}}"), v).replace(&format!("${k}"), v));
    let data = exec.iter().position(|a| a.trim_start_matches('-') == "data").and_then(|i| exec.get(i + 1));
    (exec.first().map(expand), data.map(expand))
}

fn installed() -> Option<(Option<String>, Option<String>)> {
    let unit = UNITS.iter().find_map(|f| fs::read_to_string(f).ok())?;
    Some(parse(&unit, |f| fs::read_to_string(f).unwrap_or_default()))
}

/// Gehört das Programm zum Debian-Paket?
pub fn packaged(exe: &Path) -> bool {
    let list = fs::read_to_string("/var/lib/dpkg/info/bastion-server.list").unwrap_or_default();
    let exe = exe.canonicalize().unwrap_or_else(|_| exe.to_owned());
    list.lines().any(|l| Path::new(l) == exe)
}

/// Kopiert so, dass nie ein halbes Programm liegen bleibt.
pub fn copy(from: &Path, to: &Path, mode: u32) -> Result<()> {
    let part = PathBuf::from(format!("{}.new", to.display()));
    let work = || -> Result<()> {
        fs::create_dir_all(to.parent().context("Ziel ohne Ordner")?)?;
        let mut out = File::create(&part)?;
        std::io::copy(&mut File::open(from)?, &mut out)?;
        out.set_permissions(fs::Permissions::from_mode(mode))?;
        out.sync_all()?;
        Ok(fs::rename(&part, to)?)
    };
    let r = work();
    if r.is_err() {
        let _ = fs::remove_file(&part);
    }
    r.with_context(|| format!("{} nach {}", from.display(), to.display()))
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    for e in fs::read_dir(from)? {
        let e = e?;
        let to = to.join(e.file_name());
        if e.file_type()?.is_dir() { copy_tree(&e.path(), &to)? } else { copy(&e.path(), &to, 0o755)? }
    }
    Ok(())
}

fn program(base: &str, platform: &str) -> String {
    if platform.starts_with("windows-") { format!("{base}.exe") } else { base.to_owned() }
}

pub fn own_platform() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        a => a,
    };
    format!("{}-{arch}", std::env::consts::OS)
}

/// Spielt das Release ein und sagt, ob das Server-Programm neu ist.
fn apply(from: &Path, data: &Path, exe: &Path) -> Result<bool> {
    let own = own_platform();
    let mut found: Vec<(String, PathBuf)> = vec![];
    for e in fs::read_dir(from).with_context(|| from.display().to_string())? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if e.path().join(program("bastion-agent", &name)).is_file() {
            found.push((name, e.path()));
        }
    }
    if found.is_empty() && from.join("bastion-agent").is_file() {
        found.push((own.clone(), from.to_owned()));
    }
    ensure!(!found.is_empty(), "{} enthält kein Bastion-Release (erwartet z. B. {own}/bastion-agent)", from.display());
    found.sort();
    let own_dir = &found.iter().find(|p| p.0 == own).with_context(|| format!("das Release enthält nichts für diese Plattform ({own})"))?.1;
    let new = own_dir.join("bastion-server");
    ensure!(new.is_file(), "Server-Programm fehlt im Release: {}", new.display());

    for (platform, dir) in &found {
        let (name, to) = (program("bastion-agent", platform), data.join("agents").join(platform));
        copy(&dir.join(&name), &to.join(&name), 0o755)?;
        if dir.join("VERSION").is_file() {
            copy(&dir.join("VERSION"), &to.join("VERSION"), 0o644)?;
        }
        println!("Agent-Paket {platform} bereitgestellt");
    }
    let place = exe.parent().context("Programm ohne Ordner")?;
    for base in [from, &from.join("support"), own_dir] {
        for name in ["README.md", "wiki.md", "VERBESSERUNGEN.md", "VERSION"] {
            if base.join(name).is_file() {
                copy(&base.join(name), &place.join(name), 0o644)?;
            }
        }
        if base.join("rescue").is_dir() {
            copy_tree(&base.join("rescue"), &place.join("rescue")).context("Rettungsskripte")?;
        }
    }
    let id = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    if id(&new) == id(exe) {
        println!("Server-Programm ist bereits das aus dem Release");
        return Ok(false);
    }
    // Das alte Programm bleibt für den Rückweg liegen
    let old = PathBuf::from(format!("{}.old", exe.display()));
    if exe.exists() {
        fs::rename(exe, &old).context("altes Server-Programm beiseitelegen")?;
    }
    if let Err(e) = copy(&new, exe, 0o755) {
        let _ = fs::rename(&old, exe);
        return Err(e.context("Server-Programm ersetzen"));
    }
    println!("Server-Programm ersetzt: {} (vorheriges: {})", exe.display(), old.display());
    Ok(true)
}

pub fn update(mut args: impl Iterator<Item = String>) -> Result<()> {
    const HELP: &str = "Verwendung: bastion-server update -from ORDNER [-data ORDNER] [-exe PROGRAMM] [-no-restart] [-force]";
    let (mut from, mut data, mut exe, mut restart, mut force) = (None, None, None, true, false);
    while let Some(a) = args.next() {
        let mut value = || args.next().with_context(|| format!("Wert für {a} fehlt"));
        match a.trim_start_matches('-') {
            "from" => from = Some(value()?),
            "data" => data = Some(value()?),
            "exe" => exe = Some(value()?),
            "no-restart" => restart = false,
            "force" => force = true,
            _ => bail!(HELP),
        }
    }
    let from = from.context(HELP)?;
    let service = installed();
    let (svc_exe, svc_data) = service.clone().unwrap_or_default();
    let exe = exe.or(svc_exe).map_or_else(std::env::current_exe, |e| Ok(e.into()))?;
    if packaged(&exe) && !force {
        bail!(
            "{} stammt aus dem Debian-Paket bastion-server.\nUpdate in der Weboberfläche unter Verwaltung → Updates und Wartung oder hier: sudo apt install ./bastion-server_<Version>_<Architektur>.deb\n(-force überschreibt trotzdem; dpkg weiß dann nichts von den geänderten Dateien.)",
            exe.display()
        );
    }
    let data = PathBuf::from(data.or(svc_data).unwrap_or_else(|| crate::DATA.into()));
    ensure!(data.join("bastion.db").exists(), "{} ist kein Datenverzeichnis eines Bastion-Servers (-data angeben)", data.display());
    println!("Programm: {}\nDaten:    {}", exe.display(), data.display());
    if !apply(Path::new(&from), &data, &exe)? {
        println!("Kein Neustart nötig.");
    } else if !restart || service.is_none() {
        println!("Bitte den Server neu starten, damit die neue Version läuft.");
    } else {
        println!("Starte den Dienst neu …");
        systemctl(&["restart", "bastion-server"]).with_context(|| {
            format!("Neustart. Zurück zur alten Version: {0}.old wieder in {0} umbenennen und den Dienst starten", exe.display())
        })?;
        println!("Dienst läuft mit der neuen Version.");
    }
    Ok(())
}

/// Läuft einmal, nachdem der Server in einer neuen Version gestartet ist.
pub fn after_update(s: &Server) -> Result<()> {
    let old = s.db.setting("server_version", "");
    if old == crate::VERSION {
        return Ok(());
    }
    s.db.set_setting("server_version", crate::VERSION)?;
    if old.is_empty() {
        return Ok(());
    }
    s.db.audit("Server", "version", &format!("{old} → {}", crate::VERSION));
    if s.db.setting("auto_update_agents", "") == "1" {
        let sql = "SELECT id FROM agents WHERE removed=0 AND imported=0 AND proxy=''";
        let n = s.db.column::<String>(sql, [])?.iter().filter(|id| s.queue_update(id, "Server-Update").is_ok()).count();
        log!("Server-Update {old} → {}: {n} Agents erhalten das Update", crate::VERSION);
    }
    if s.db.setting("auto_rescue_build", "1") != "0" && s.path(&["rescue", "winpe.wim"]).exists() {
        log!("Rettungssystem nicht neu gebaut: {}", crate::rescue::NO_BUILD);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_units() {
        let unit = "[Service]\nEnvironment=\"BASTION_DATA=/var/lib/b\" X=1\nEnvironmentFile=-/etc/default/bastion\nExecStart=/usr/bin/bastion-server -data ${BASTION_DATA} -listen :8443\n";
        let none = |_: &str| String::new();
        assert_eq!(parse(unit, none), (Some("/usr/bin/bastion-server".into()), Some("/var/lib/b".into())));
        let file = |f: &str| if f == "/etc/default/bastion" { "# x\nBASTION_DATA='/srv/b c'\n".into() } else { String::new() };
        assert_eq!(parse(unit, file).1.unwrap(), "/srv/b c");
        assert_eq!(parse("ExecStart=\"/opt/a b/s\" -data \"/x y\"", none), (Some("/opt/a b/s".into()), Some("/x y".into())));
        assert_eq!(parse("", none), (None, None));
    }

    #[test]
    fn replaces_programs() {
        let dir = std::env::temp_dir().join(format!("bastion-update-{}", std::process::id()));
        let (from, data, exe) = (dir.join("neu"), dir.join("daten"), dir.join("app/bastion-server"));
        let write = |p: PathBuf, text: &str| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        write(exe.clone(), "alt");
        assert!(apply(&dir.join("app"), &data, &exe).is_err());
        let own = from.join(own_platform());
        write(own.join("bastion-agent"), "agent");
        assert!(apply(&from, &data, &exe).is_err() && fs::read(&exe).unwrap() == b"alt");
        write(own.join("bastion-server"), "neu");
        write(from.join("windows-amd64/bastion-agent.exe"), "agent");
        write(from.join("rescue/linux/build.sh"), "skript");
        assert!(apply(&from, &data, &exe).unwrap());
        assert_eq!((fs::read(&exe).unwrap(), fs::read(dir.join("app/bastion-server.old")).unwrap()), (b"neu".to_vec(), b"alt".to_vec()));
        assert!(data.join("agents/windows-amd64/bastion-agent.exe").exists() && dir.join("app/rescue/linux/build.sh").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
