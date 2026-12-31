//! Eingebaute Festplatten: SMART-Werte, Einrichten mit und ohne RAID, Einhängen.
//!
//! Das RAID ist das normale von Linux (md). Die Backups lassen sich damit auch
//! ohne Bastion auf jedem Linux lesen. `mdadm` und `smartctl` liegen dem Paket
//! bei, der Rest gehört zu jedem Debian und Ubuntu.

use crate::auth::User;
use crate::db::now;
use crate::http::{App, Code, Reply, Req, fail, json, ok};
use crate::iscsi::Target;
use crate::state::{Server, disk_free, lock};
use anyhow::{Context, Result, anyhow, bail, ensure};
use rustix::mount::{MountFlags, mount};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
/// So viel bleibt am Ende einer Platte frei, denn eine Ersatzplatte gleicher
/// Größe ist oft ein paar Sektoren kleiner.
const SPARE: u64 = 128 * MIB;
const MOUNTABLE: [&str; 3] = ["ext4", "xfs", "btrfs"];
/// Es richtet immer nur einer ein.
pub static SETUP: Mutex<()> = Mutex::new(());

// ---------- Befehle ----------

fn tool(name: &str) -> PathBuf {
    let own = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("tools").join(name))).filter(|p| p.is_file());
    own.unwrap_or_else(|| name.into())
}

fn command(name: &str, args: &[&str]) -> Command {
    let mut c = Command::new(tool(name));
    // Ohne die Regeln eines installierten mdadm legt udev keine Geräte dafür an
    c.args(args).env("LC_ALL", "C").env("MDADM_NO_UDEV", "1").stdin(Stdio::null());
    c
}

pub fn run(name: &str, args: &[&str]) -> Result<String> {
    let o = command(name, args).output().with_context(|| format!("{name} fehlt"))?;
    ensure!(o.status.success(), "{name}: {}", String::from_utf8_lossy(&[o.stderr, o.stdout].concat()).trim());
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn read(p: impl AsRef<Path>) -> String {
    fs::read_to_string(p).unwrap_or_default().trim().to_owned()
}

// ---------- Was ist eingebaut ----------

#[derive(Debug, Clone, Default)]
struct Node {
    name: String,
    kind: String,
    size: u64,
    rotates: bool,
    bus: String,
    model: String,
    serial: String,
    fs: String,
    uuid: String,
    label: String,
    number: String,
    mounts: Vec<String>,
    children: Vec<Node>,
}

/// Ältere Fassungen von lsblk schreiben Zahlen und Ja/Nein als Text.
fn node(v: &Value) -> Node {
    let text = |k: &str| match &v[k] {
        Value::String(s) => s.trim().to_owned(),
        Value::Null => String::new(),
        x => x.to_string(),
    };
    Node {
        name: text("kname"),
        kind: text("type"),
        size: text("size").parse().unwrap_or(0),
        rotates: ["1", "true"].contains(&&*text("rota")),
        bus: text("tran"),
        model: text("model"),
        serial: text("serial"),
        fs: text("fstype"),
        uuid: text("uuid"),
        label: text("label"),
        number: text("maj:min"),
        mounts: Some(text("mountpoint")).filter(|m| !m.is_empty()).into_iter().collect(),
        children: v["children"].as_array().into_iter().flatten().map(node).collect(),
    }
}

impl Node {
    fn all(&self) -> Vec<&Self> {
        let mut out = vec![self];
        self.children.iter().for_each(|c| out.extend(c.all()));
        out
    }

    fn dev(&self) -> String {
        format!("/dev/{}", self.name)
    }

    fn state(&self) -> &'static str {
        let all = self.all();
        let mounts = || all.iter().flat_map(|n| &n.mounts);
        if mounts().any(|m| m.starts_with("/run/bastion-server/")) {
            "storage"
        } else if mounts().any(|m| m == "/" || m == "[SWAP]" || m.starts_with("/boot")) {
            "system"
        } else if mounts().next().is_some()
            || all
                .iter()
                .any(|n| ["lvm", "crypt", "mpath"].contains(&&*n.kind) || ["zfs_member", "LVM2_member", "ceph_bluestore"].contains(&&*n.fs))
        {
            "used"
        } else if all.len() > 1 || !self.fs.is_empty() {
            "data"
        } else {
            "free"
        }
    }
}

fn scan() -> Result<Vec<Node>> {
    // Nur mit NAME stehen die Partitionen unter ihrer Platte
    let text = run("lsblk", &["-J", "-b", "-o", "NAME,KNAME,TYPE,SIZE,ROTA,TRAN,MODEL,SERIAL,FSTYPE,UUID,LABEL,MAJ:MIN,MOUNTPOINT"])?;
    let v: Value = serde_json::from_str(&text).context("lsblk")?;
    let real = |n: &Node| n.kind == "disk" && n.size > 0 && !["zram", "ram", "nbd", "mtd", "fd"].iter().any(|p| n.name.starts_with(p));
    let all: Vec<_> = v["blockdevices"].as_array().into_iter().flatten().map(node).filter(real).collect();
    // Eine übersehene Partition ließe eine volle Platte leer aussehen
    for d in &all {
        let parts =
            fs::read_dir(Path::new("/sys/class/block").join(&d.name))?.flatten().filter(|e| e.path().join("partition").exists()).count();
        let seen = d.children.iter().filter(|c| c.kind == "part").count();
        ensure!(parts == seen, "Partitionen auf {} nicht erkannt ({seen} von {parts})", d.name);
    }
    Ok(all)
}

// ---------- SMART ----------

/// Die Werte, die etwas über den Zustand sagen.
fn assess(v: &Value) -> Option<Value> {
    let nvme = &v["nvme_smart_health_information_log"];
    let attribute = |id: i64| {
        let all = v["ata_smart_attributes"]["table"].as_array()?;
        all.iter().find(|a| a["id"] == id)?["raw"]["value"].as_i64()
    };
    let passed = v["smart_status"]["passed"].as_bool()?;
    // 5 ersetzte, 197 unlesbare, 198 nicht korrigierbare Sektoren
    let sectors: i64 = [5, 197, 198].iter().filter_map(|id| attribute(*id)).sum::<i64>()
        + nvme["media_errors"].as_i64().unwrap_or(0)
        + v["scsi_grown_defect_list"].as_i64().unwrap_or(0);
    let worn = nvme["percentage_used"].as_i64();
    let critical = nvme["critical_warning"].as_i64().unwrap_or(0) != 0;
    let state = if !passed || critical {
        "bad"
    } else if sectors > 0 || worn.is_some_and(|w| w >= 90) {
        "warn"
    } else {
        "ok"
    };
    Some(json!({"state": state, "sectors": sectors, "worn": worn, "temperature": v["temperature"]["current"].as_i64(),
        "hours": v["power_on_time"]["hours"].as_i64()}))
}

#[derive(Default)]
pub struct Smart(Mutex<HashMap<String, (Instant, Option<Value>)>>);

impl Smart {
    /// Höchstens eine Stunde alt. Eine schlafende Platte weckt die Frage nicht.
    fn of(&self, disks: &[Node]) -> HashMap<String, Value> {
        let key = |d: &Node| format!("{} {}", d.name, d.serial);
        let fresh = |d: &Node| lock(&self.0).get(&key(d)).is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(3600));
        std::thread::scope(|t| {
            // Was auf dem NAS dahinter steht, sagt SMART nicht
            for d in disks.iter().filter(|d| d.bus != "iscsi" && !fresh(d)) {
                t.spawn(move || {
                    let out =
                        command("timeout", &["20", &tool("smartctl").to_string_lossy(), "-n", "standby", "-j", "-a", &d.dev()]).output();
                    let v = out.ok().and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok()).and_then(|v| assess(&v));
                    let mut all = lock(&self.0);
                    let old = all.remove(&key(d)).and_then(|o| o.1);
                    all.insert(key(d), (Instant::now(), v.or(old)));
                });
            }
        });
        let all = lock(&self.0);
        disks.iter().filter_map(|d| Some((d.name.clone(), all.get(&key(d))?.1.clone()?))).collect()
    }
}

// ---------- RAID ----------

/// Der laufende Verbund mit dieser Kennung, zum Beispiel `md127`.
fn array(uuid: &str) -> Option<String> {
    let names = fs::read_dir("/sys/block").ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    names.filter(|n| n.starts_with("md")).find(|n| {
        let d = run("mdadm", &["--detail", "--export", &format!("/dev/{n}")]).unwrap_or_default();
        d.lines().any(|l| l.strip_prefix("MD_UUID=").is_some_and(|u| plain(u) == plain(uuid)))
    })
}

/// lsblk und mdadm trennen dieselbe Kennung verschieden.
fn plain(uuid: &str) -> String {
    uuid.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_lowercase()
}

fn colons(uuid: &str) -> String {
    plain(uuid).as_bytes().chunks(8).map(String::from_utf8_lossy).collect::<Vec<_>>().join(":")
}

fn free_md() -> Result<String> {
    (0..128).rev().map(|n| format!("md{n}")).find(|n| !Path::new("/sys/block").join(n).exists()).context("zu viele RAID-Verbünde")
}

/// Setzt einen Verbund zusammen, wenn er noch nicht läuft.
fn assemble(uuid: &str) -> Result<String> {
    if let Some(n) = array(uuid) {
        if read(format!("/sys/block/{n}/md/array_state")) != "inactive" {
            return Ok(n);
        }
        run("mdadm", &["--stop", &format!("/dev/{n}")])?;
    }
    let (name, uuid) = (free_md()?, format!("--uuid={}", colons(uuid)));
    let dev = format!("/dev/{name}");
    let args = ["--assemble", &dev, &uuid, "--config=partitions"];
    let Err(e) = run("mdadm", &args) else { return Ok(name) };
    let _ = run("mdadm", &["--stop", &dev]);
    // Beim Hochfahren meldet sich manche Platte erst spät. Fehlt sie danach
    // immer noch, läuft der Verbund ohne sie.
    let up = read("/proc/uptime").split('.').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(u64::MAX);
    ensure!(up > 90, "Platten werden noch gesucht: {e:#}");
    run("mdadm", &[&args[..], &["--run"]].concat()).map(|_| name).context("Die Platten dieses Speichers fehlen oder sind defekt")
}

fn raid_state(name: &str) -> Option<Value> {
    let md = Path::new("/sys/block").join(name).join("md");
    let level = Some(read(md.join("level"))).filter(|l| !l.is_empty())?;
    let members = fs::read_dir(&md).ok()?.flatten().filter_map(|e| Some(e.file_name().to_str()?.strip_prefix("dev-")?.to_owned()));
    let failed: Vec<_> = members.filter(|m| read(md.join(format!("dev-{m}/state"))).contains("faulty")).collect();
    let part = |t: String| t.split_once(" / ").and_then(|(a, b)| Some(a.parse::<f64>().ok()? * 100.0 / b.parse::<f64>().ok()?));
    Some(json!({"level": level, "disks": read(md.join("raid_disks")).parse::<i64>().unwrap_or(0),
        "missing": read(md.join("degraded")).parse::<i64>().unwrap_or(0), "failed": failed,
        "action": read(md.join("sync_action")), "percent": part(read(md.join("sync_completed")))}))
}

// ---------- Einhängen ----------

/// Adresse im Speicherort: `KENNUNG` des Dateisystems, `raid:VERBUND/KENNUNG`
/// oder `iscsi:PORTAL,IQN/KENNUNG`.
fn device(address: &str) -> Result<String> {
    if let Some(t) = Target::parse(address) {
        t.login()?;
        let uuid = address.rsplit('/').next().unwrap_or("");
        // Nach dem Anmelden dauert es, bis das Laufwerk erscheint
        for _ in 0..30 {
            if let Ok(d) = device(uuid) {
                return Ok(d);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        bail!("Das iSCSI-Laufwerk fehlt. Ist es auf dem NAS noch freigegeben?");
    }
    let Some((md, _)) = address.strip_prefix("raid:").and_then(|a| a.split_once('/')) else {
        let link = Path::new("/dev/disk/by-uuid").join(address);
        if let Ok(p) = fs::canonicalize(link) {
            return Ok(p.to_string_lossy().into_owned());
        }
        return run("blkid", &["-U", address]).map(|o| o.trim().to_owned()).ok().context("Die Festplatte fehlt. Ist sie angeschlossen?");
    };
    Ok(format!("/dev/{}", assemble(md)?))
}

fn probe(dev: &str, what: &str) -> Result<String> {
    Ok(run("blkid", &["-p", "-s", what, "-o", "value", dev]).with_context(|| format!("{dev} hat kein Dateisystem"))?.trim().to_owned())
}

pub fn connect(address: &str, dir: &Path) -> Result<()> {
    let dev = device(address)?;
    let kind = probe(&dev, "TYPE")?;
    ensure!(MOUNTABLE.contains(&&*kind), "Dateisystem {kind} wird nicht unterstützt");
    let want = address.rsplit('/').next().unwrap_or(address);
    ensure!(probe(&dev, "UUID")? == want, "Auf {dev} liegt ein anderes Dateisystem");
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let flags = MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC | MountFlags::NOATIME;
    mount(&*dev, dir, &*kind, flags, None).map_err(|e| anyhow!("{dev} einhängen: {}", std::io::Error::from(e)))
}

/// Gibt die Platten frei, nachdem das Dateisystem gelöst ist.
pub fn release(s: &Server, address: &str) {
    if let Some(t) = Target::parse(address) {
        // Auf einem Ziel können mehrere Speicherorte liegen
        if !crate::iscsi::wanted(s, &t) {
            t.logout();
        }
    }
    if let Some(n) = address.strip_prefix("raid:").and_then(|a| array(a.split('/').next()?)) {
        let _ = run("mdadm", &["--stop", &format!("/dev/{n}")]);
    }
}

/// Wird eine dieser Platten benutzt?
pub fn busy(names: &[String]) -> Result<bool> {
    Ok(scan()?.iter().any(|d| names.contains(&d.name) && !["free", "data"].contains(&d.state())))
}

/// Löst iSCSI-Laufwerke, wenn der Server endet. Beim Herunterfahren ist das
/// Netz sonst weg, bevor Linux sie aushängt.
pub fn park(s: &Server) {
    for x in s.storages().unwrap_or_default().iter().filter(|x| Target::parse(&x.address).is_some()) {
        crate::share::disconnect(&x.path);
    }
}

// ---------- Einrichten ----------

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
struct Pick {
    name: String,
    serial: String,
    size: u64,
}

/// Die gewählte Platte. Nach dem Umstecken hieße eine andere so.
fn chosen(p: &Pick, all: &[Node]) -> Result<Node> {
    let d = all.iter().find(|d| d.name == p.name && d.serial == p.serial && d.size == p.size);
    let d = d.with_context(|| format!("Die Platte {} ist nicht mehr da. Bitte neu auswählen", p.name))?;
    ensure!(["free", "data"].contains(&d.state()), "Die Platte {} wird benutzt", p.name);
    Ok(d.clone())
}

/// Löscht eine Platte und legt eine Partition über die ganze Größe an.
fn prepare(d: &Node, raid: bool) -> Result<String> {
    for md in d.all().iter().filter(|n| n.kind.starts_with("raid") || n.kind == "md") {
        run("mdadm", &["--stop", &md.dev()])?;
    }
    // Der Kern lehnt das ab, solange irgendetwas die Platte benutzt
    let excl = rustix::fs::OFlags::EXCL.bits() as i32;
    let busy = OpenOptions::new().read(true).custom_flags(excl).open(d.dev());
    drop(busy.with_context(|| format!("Die Platte {} wird benutzt oder ist gesperrt", d.name))?);
    for n in d.all().iter().rev().filter(|n| ["part", "disk"].contains(&&*n.kind)) {
        // Nach jedem Schreiben liest der Kern die Aufteilung neu ein, so lange
        // ist die Partition weg
        let mut last = Ok(String::new());
        for _ in 0..5 {
            let _ = run("udevadm", &["settle", "-t", "10"]);
            last = run("wipefs", &["-a", "-f", &n.dev()]);
            if last.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        last?;
    }
    let size = d.size.saturating_sub(SPARE + 2 * MIB) / MIB;
    ensure!(size > 1024, "Die Platte {} ist zu klein", d.name);
    let kind = if raid { "A19D880F-05FC-4D3B-A006-743F0F84911E" } else { "0FC63DAF-8483-4772-8E79-3D69D8477DE4" };
    // Ohne die ersten beiden Angaben scheitert sfdisk an Laufwerken auf einem
    // NAS, die lieber mehrere MiB am Stück schreiben
    let mut c = command("sfdisk", &["--wipe", "always", "--wipe-partitions", "always", &d.dev()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("sfdisk fehlt")?;
    c.stdin
        .take()
        .context("sfdisk")?
        .write_all(format!("label: gpt\nfirst-lba: 2048\ngrain: 1M\nstart=1MiB, size={size}MiB, type={kind}\n").as_bytes())?;
    let o = c.wait_with_output()?;
    ensure!(o.status.success(), "{} aufteilen: {}", d.name, String::from_utf8_lossy(&o.stderr).trim());
    let _ = run("udevadm", &["settle", "-t", "10"]);
    let sys = Path::new("/sys/class/block").join(&d.name);
    for _ in 0..50 {
        let part = fs::read_dir(&sys)?.flatten().find(|e| e.path().join("partition").exists());
        if let Some(p) = part.map(|e| format!("/dev/{}", e.file_name().to_string_lossy())).filter(|p| Path::new(p).exists()) {
            return Ok(p);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("Die neue Partition auf {} erscheint nicht", d.name)
}

fn least(level: &str) -> Option<usize> {
    Some(match level {
        "single" => 1,
        "raid1" => 2,
        "raid5" => 3,
        "raid6" | "raid10" => 4,
        _ => return None,
    })
}

/// Vor dem Löschen: Kann dieser Server das Dateisystem auch einhängen?
fn supported(kind: &str) -> Result<()> {
    ensure!(MOUNTABLE.contains(&kind), "unbekanntes Dateisystem");
    let known = || read("/proc/filesystems").lines().any(|l| l.split_whitespace().last() == Some(kind));
    if !known() {
        let _ = run("modprobe", &[kind]);
    }
    ensure!(known(), "Das Linux dieses Servers kennt {kind} nicht. Bitte ein anderes Dateisystem wählen");
    Ok(())
}

/// Neuere Eigenschaften bleiben aus, damit auch ältere Server die Platten lesen.
fn format(kind: &str, dev: &str) -> Result<()> {
    // Aus denselben Platten taucht im neuen Verbund auf, was früher in einem
    // anderen lag. Mit zwei Kennungen erkennt blkid keines der Dateisysteme
    run("wipefs", &["-a", "-f", dev])?;
    match kind {
        "xfs" => {
            // Zeitstempel nach 2038 versteht Linux erst ab 5.10
            let release = read("/proc/sys/kernel/osrelease");
            let mut v = release.split(['.', '-']).map(|n| n.parse().unwrap_or(0));
            let new = u8::from((v.next(), v.next()) >= (Some(5), Some(10)));
            let meta = format!("crc=1,finobt=1,reflink=1,rmapbt=0,metadir=0,autofsck=0,bigtime={new},inobtcount={new}");
            let args = ["-q", "-f", "-L", "bastion", "-m", &meta, "-i", "sparse=1,nrext64=0,exchange=0", "-n", "parent=0", dev];
            run("mkfs.xfs", &args)?;
        }
        "btrfs" => drop(run("mkfs.btrfs", &["-q", "-f", "-L", "bastion", "-O", "^block-group-tree", dev])?),
        // Wenige große Dateien: Das spart auf großen Platten viel Platz und Zeit
        _ => drop(run("mkfs.ext4", &["-q", "-F", "-m", "0", "-i", "65536", "-L", "bastion", dev])?),
    }
    Ok(())
}

/// Löscht die Platten, baut den Verbund und das Dateisystem. Liefert die Adresse.
fn build(level: &str, kind: &str, picks: &[Pick]) -> Result<String> {
    supported(kind)?;
    let min = least(level).context("unbekannte Aufteilung")?;
    ensure!(picks.len() >= min && (level != "single" || picks.len() == 1), "Dafür sind mindestens {min} Platten nötig");
    let all = scan()?;
    // Erst alle prüfen, dann die erste anfassen
    let disks = picks.iter().map(|p| chosen(p, &all)).collect::<Result<Vec<_>>>()?;
    let mut names: Vec<_> = disks.iter().map(|d| &d.name).collect();
    names.sort();
    names.dedup();
    ensure!(names.len() == disks.len(), "Eine Platte ist doppelt gewählt");
    let raid = level != "single";
    let remote = crate::iscsi::target_of(&disks[0].name);
    ensure!(!raid || disks.iter().all(|d| d.bus != "iscsi"), "Ein RAID aus iSCSI-Laufwerken ist nicht möglich. Das übernimmt das NAS");
    let mut parts = vec![];
    for d in &disks {
        parts.push(prepare(d, raid)?);
    }
    let (dev, md) = if raid {
        let dev = format!("/dev/{}", free_md()?);
        let (l, n) = (format!("--level={}", &level[4..]), format!("--raid-devices={}", parts.len()));
        let mut args = vec!["--create", &dev, "--run", "--metadata=1.2", "--homehost=any", "--name=bastion", "--bitmap=internal", &l, &n];
        args.extend(parts.iter().map(|p| &**p));
        run("mdadm", &args)?;
        let d = run("mdadm", &["--detail", "--export", &dev])?;
        let md = d.lines().find_map(|l| l.strip_prefix("MD_UUID=")).context("RAID ohne Kennung")?.to_owned();
        (dev, Some(md))
    } else {
        (parts.remove(0), None)
    };
    format(kind, &dev)?;
    let fs = probe(&dev, "UUID")?;
    let place = md.map(|md| format!("raid:{md}/")).or(remote.map(|t| t.prefix())).unwrap_or_default();
    Ok(place + &fs)
}

fn add_storage(s: &App, u: &User, name: &str, address: &str, how: &str) -> Reply {
    let id =
        s.db.insert("INSERT INTO storages(name,kind,path,username,is_default,created) VALUES(?,'disk',?,'',0,?)", (name, address, now()))?;
    let x = s.storage(id)?;
    let open = || {
        crate::share::once(&x.path, || connect(address, &x.path))?;
        crate::admin::own_or_empty(s, &x.path)?;
        s.store(id).map(drop)
    };
    if let Err(e) = open() {
        s.db.exec("DELETE FROM storages WHERE id=?", [id])?;
        crate::share::disconnect(&x.path);
        release(s, address);
        return Err(e).code(400);
    }
    s.db.audit(&u.name, "storage_create", &format!("{name} {how}"));
    json(&json!({"id": id}))
}

// ---------- Schnittstelle ----------

pub fn list(s: &App, _: &Req, _: &User) -> Reply {
    json(&overview(s)?)
}

fn overview(s: &Server) -> Result<Value> {
    // Welcher Speicherort liegt auf welcher Platte? Zuerst, denn die Frage
    // setzt nach einem Neustart auch das RAID zusammen.
    let mut on: HashMap<String, Vec<i64>> = HashMap::new();
    for x in s.storages()?.iter().filter(|x| ["local", "disk"].contains(&&*x.kind)) {
        if let Some(d) = s.volume(x.id).ok().and_then(|v| v.device) {
            on.entry(format!("{}:{}", rustix::fs::major(d), rustix::fs::minor(d))).or_default().push(x.id);
        }
    }
    let disks = scan()?;
    let smart = s.smart.of(&disks);
    let (mut out, mut keep, mut mounted, mut raids) = (vec![], vec![], vec![], HashMap::<String, Value>::new());
    for d in &disks {
        let (all, state) = (d.all(), d.state());
        let ids: Vec<_> = all.iter().filter_map(|n| on.get(&n.number)).flatten().collect();
        for n in all.iter().filter(|n| n.name.starts_with("md")) {
            if let Some(r) = raid_state(&n.name) {
                raids.insert(n.name.clone(), r);
            }
        }
        let mut content: Vec<_> = all.iter().map(|n| &*n.fs).filter(|f| !f.is_empty()).collect();
        content.sort_unstable();
        content.dedup();
        if state == "data" {
            for n in &all {
                let id = match &*n.fs {
                    "linux_raid_member" if n.children.is_empty() => format!("raid:{}", plain(&n.uuid)),
                    f if MOUNTABLE.contains(&f) => n.uuid.clone(),
                    _ => continue,
                };
                match keep.iter_mut().find(|k: &&mut Value| k["id"] == *id) {
                    Some(k) => k["disks"].as_array_mut().context("Liste")?.push(json!(d.name)),
                    None => keep.push(json!({"id": id, "label": n.label, "fs": n.fs, "size": n.size, "disks": [d.name]})),
                }
            }
        }
        // Schon eingehängt, zum Beispiel über /etc/fstab: als Ordner verwendbar
        for n in all.iter().filter(|n| state == "used" && MOUNTABLE.contains(&&*n.fs) && !on.contains_key(&n.number)) {
            for path in n.mounts.iter().filter(|m| m.starts_with('/')) {
                match mounted.iter_mut().find(|k: &&mut Value| k["path"] == **path) {
                    Some(k) => k["disks"].as_array_mut().context("Liste")?.push(json!(d.name)),
                    None => {
                        let (free, _) = disk_free(Path::new(path)).unwrap_or_default();
                        mounted.push(json!({"path": path, "fs": n.fs, "free": free, "disks": [d.name]}));
                    }
                }
            }
        }
        let kind = if d.bus == "iscsi" {
            "iSCSI"
        } else if d.bus == "nvme" || d.name.starts_with("nvme") {
            "NVMe"
        } else if d.rotates {
            "HDD"
        } else {
            "SSD"
        };
        out.push(json!({"name": d.name, "model": d.model, "serial": d.serial, "size": d.size, "kind": kind, "usb": d.bus == "usb",
            "state": state, "content": content, "storages": ids, "raid": all.iter().find(|n| n.name.starts_with("md")).map(|n| &n.name),
            "smart": smart.get(&d.name), "target": crate::iscsi::target_of(&d.name).map(|t| t.json())}));
    }
    Ok(json!({"disks": out, "raids": raids, "keep": keep, "mounted": mounted}))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Setup {
    name: String,
    level: String,
    disks: Vec<Pick>,
    /// Dateisystem, ohne Angabe ext4.
    fs: String,
    /// Vorhandenes Dateisystem oder Verbund behalten.
    keep: String,
}

pub fn create(s: &App, r: &Req, u: &User) -> Reply {
    let q: Setup = r.json()?;
    let name = q.name.trim();
    if name.is_empty() {
        return fail(400, "Name angeben");
    }
    let _one = lock(&SETUP);
    if q.keep.is_empty() {
        let kind = if q.fs.is_empty() { "ext4" } else { &q.fs };
        let address = build(&q.level, kind, &q.disks).code(400)?;
        let names: Vec<_> = q.disks.iter().map(|d| format!("{} ({})", d.name, d.serial)).collect();
        return add_storage(s, u, name, &address, &format!("{} mit {kind} auf {}, Platten gelöscht", q.level, names.join(", ")));
    }
    let address = existing(&q.keep).code(400)?;
    if s.storages()?.iter().any(|x| x.address == address) {
        return fail(409, "Dieser Datenträger ist bereits ein Speicherort");
    }
    add_storage(s, u, name, &address, "vorhandener Datenträger")
}

fn existing(id: &str) -> Result<String> {
    if let Some(md) = id.strip_prefix("raid:") {
        let n = assemble(md)?;
        let fs = probe(&format!("/dev/{n}"), "UUID")?;
        return Ok(format!("raid:{}/{fs}", colons(md)));
    }
    let all = scan()?;
    let mut free = all.iter().filter(|d| d.state() == "data").flat_map(|d| d.all().into_iter().map(move |n| (d, n)));
    let (d, n) = free.find(|(_, n)| n.uuid == id).context("Der Datenträger ist nicht mehr da oder wird benutzt")?;
    // Liegt es auf einem Verbund, gehört der zur Adresse
    let member = d.all().into_iter().find(|m| m.fs == "linux_raid_member" && n.name.starts_with("md"));
    let place = member.map(|m| format!("raid:{}/", colons(&m.uuid))).or(crate::iscsi::target_of(&d.name).map(|t| t.prefix()));
    Ok(place.unwrap_or_default() + id)
}

/// Nimmt eine neue Platte in einen Verbund auf, dem eine fehlt.
pub fn replace(s: &App, r: &Req, u: &User) -> Reply {
    let p: Pick = r.json()?;
    let x = s.storage(r.id()).code(404)?;
    let _one = lock(&SETUP);
    let work = || -> Result<()> {
        let md = x.address.strip_prefix("raid:").and_then(|a| a.split('/').next()).context("Dieser Speicherort hat kein RAID")?;
        let name = array(md).context("Das RAID läuft nicht")?;
        let state = raid_state(&name).context("Das RAID läuft nicht")?;
        ensure!(state["missing"].as_i64() > Some(0), "Dem RAID fehlt keine Platte");
        ensure!(state["action"] == "idle", "Das RAID wird gerade schon wiederhergestellt");
        let part = prepare(&chosen(&p, &scan()?)?, true)?;
        let dev = format!("/dev/{name}");
        for gone in ["failed", "detached"] {
            let _ = run("mdadm", &[&dev, "--remove", gone]);
        }
        run("mdadm", &[&dev, "--add", &part]).map(drop)
    };
    work().code(400)?;
    s.db.audit(&u.name, "storage_disk_replace", &format!("{}: {} ({})", x.name, p.name, p.serial));
    ok()
}

// ---------- Meldungen ----------

/// Läuft nebenher, weil eine sterbende Platte lange nicht antwortet.
pub fn watch(s: &Server) {
    let mut last: Option<Instant> = None;
    while !s.stopping() {
        if last.is_none_or(|l| l.elapsed() > Duration::from_secs(60)) {
            last = Some(Instant::now());
            match overview(s) {
                Ok(v) => {
                    let all = problems(&v);
                    if let Err(e) = crate::mail::disks(s, &all) {
                        log!("E-Mail zu den Festplatten: {e:#}");
                    }
                    *lock(&s.disk_problems) = all;
                }
                Err(e) => log!("Festplatten prüfen: {e:#}"),
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn problems(v: &Value) -> Vec<String> {
    let mut out = vec![];
    for d in v["disks"].as_array().into_iter().flatten() {
        let (name, model) = (d["name"].as_str().unwrap_or(""), d["model"].as_str().unwrap_or(""));
        let which = format!("Festplatte {name} im Server ({model}, Seriennummer {})", d["serial"].as_str().unwrap_or("unbekannt"));
        match d["smart"]["state"].as_str() {
            Some("bad") => out.push(format!("{which} meldet einen Defekt. Bald ersetzen.")),
            Some("warn") if d["smart"]["sectors"].as_i64() > Some(0) => {
                out.push(format!("{which} hat {} fehlerhafte Sektoren. Im Auge behalten und Ersatz bereithalten.", d["smart"]["sectors"]));
            }
            Some("warn") => out.push(format!("{which} ist zu {} % abgenutzt.", d["smart"]["worn"])),
            _ => {}
        }
    }
    for (_, r) in v["raids"].as_object().into_iter().flatten().filter(|(_, r)| r["missing"].as_i64() > Some(0)) {
        out.push(if r["action"] == "recover" {
            "Das RAID im Server wird gerade auf die neue Platte wiederhergestellt.".to_owned()
        } else {
            "Im RAID des Servers ist eine Festplatte ausgefallen. Unter Speicher die Platte ersetzen.".to_owned()
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(v: Value) -> Node {
        node(&v)
    }

    #[test]
    fn states() {
        let part = |fs: &str, at: &str| json!({"kname": "sda1", "type": "part", "size": 1, "fstype": fs, "mountpoint": at});
        for (want, children) in [
            ("free", json!([])),
            ("data", json!([part("ntfs", "")])),
            ("used", json!([part("ext4", "/daten")])),
            ("used", json!([part("LVM2_member", "")])),
            ("used", json!([part("zfs_member", "")])),
            ("system", json!([part("vfat", ""), part("ext4", "/")])),
            ("storage", json!([part("ext4", "/run/bastion-server/0123456789ab/4")])),
        ] {
            let d = disk(json!({"kname": "sda", "type": "disk", "size": "4000787030016", "rota": "1", "children": children}));
            assert_eq!(d.state(), want);
            assert!(d.rotates && d.size == 4_000_787_030_016);
        }
    }

    #[test]
    fn only_the_chosen_disk() {
        let all = [disk(json!({"kname": "sdb", "type": "disk", "size": 1000, "serial": "A1"}))];
        let pick = |name: &str, serial: &str, size| Pick { name: name.into(), serial: serial.into(), size };
        assert!(chosen(&pick("sdb", "A1", 1000), &all).is_ok());
        for p in [pick("sdb", "B2", 1000), pick("sdc", "A1", 1000), pick("sdb", "A1", 2000)] {
            assert!(chosen(&p, &all).is_err());
        }
    }

    #[test]
    fn smart_values() {
        let ata = |ok: bool, sectors: i64| {
            assess(&json!({"smart_status": {"passed": ok}, "temperature": {"current": 33}, "power_on_time": {"hours": 736},
                "ata_smart_attributes": {"table": [{"id": 5, "raw": {"value": 0}}, {"id": 197, "raw": {"value": sectors}}]}}))
            .unwrap()
        };
        assert_eq!(ata(true, 0), json!({"state": "ok", "sectors": 0, "worn": null, "temperature": 33, "hours": 736}));
        assert_eq!(ata(true, 8)["state"], "warn");
        assert_eq!(ata(false, 0)["state"], "bad");
        let nvme = assess(
            &json!({"smart_status": {"passed": true}, "nvme_smart_health_information_log": {"critical_warning": 0, "percentage_used": 95}}),
        );
        assert_eq!(nvme.unwrap()["state"], "warn");
        assert_eq!(assess(&json!({"smart_support": {"available": false}})), None);
    }

    #[test]
    fn array_names() {
        assert_eq!(colons("0D1C2B3A-1111-2222-3333-444455556666"), "0d1c2b3a:11112222:33334444:55556666");
        assert_eq!(plain("0d1c2b3a:11112222:33334444:55556666"), plain("0D1C2B3A-1111-2222-3333-444455556666"));
    }
}
