//! Woher der Auftrag kommt: aus einer Exportdatei, durch Anmeldung am Server
//! oder mit einem Code aus der Weboberfläche. Dazu das Einrichten des Netzes.

use super::ui::{Server, Side, Ui, addresses};
use super::{Net, Order, Source, Ticket, cards, os, renew, save};
use crate::client::Client;
use crate::report::Report;
use crate::system::Nic;
use crate::{clock, say};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::bundle::{Reader, is_public};
use bastion_core::human;
use bastion_core::model::{Snapshot, nullable};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::thread::sleep;
use std::time::{Duration, Instant};

pub const SHORT: Duration = Duration::from_secs(30);

pub enum Choice {
    Order(Box<Order>),
    Reboot,
    Leave,
}

// ---------- Netz ----------

fn has_address() -> bool {
    cards().iter().any(|c| !c.v4().is_empty())
}

fn wait_for_address(limit: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(limit);
    loop {
        if has_address() || Instant::now() > end {
            return has_address();
        }
        sleep(Duration::from_secs(1));
    }
}

/// `192.0.2.20/24`, `192.0.2.20 255.255.255.0` oder ohne Maske.
fn parse_address(s: &str) -> Result<(Ipv4Addr, u32)> {
    let (ip, mask) = s.trim().split_once(['/', ' ']).unwrap_or((s.trim(), "24"));
    let ip = ip.parse().ok().with_context(|| format!("IP-Adresse {ip:?} ungültig"))?;
    let mask = mask.trim();
    let bits = match (mask.parse::<u32>(), mask.parse::<Ipv4Addr>().map(u32::from)) {
        (Ok(n @ 1..=32), _) => n,
        (_, Ok(m)) if m != 0 && m.leading_ones() + m.trailing_zeros() == 32 => m.leading_ones(),
        _ => bail!("Präfix oder Netzmaske {mask:?} ungültig"),
    };
    Ok((ip, bits))
}

/// Richtet das Netz ein, wenn niemand davor sitzt: feste Adressen wie vor dem
/// Neustart, sonst DHCP und erst danach die letzte bekannte Adresse.
pub fn saved_network(ui: &Ui, rep: &Report, saved: &[Net]) {
    if has_address() {
        return;
    }
    let cards = cards();
    // Eine einzige Karte gehört zu den einzigen Angaben, auch wenn ihre
    // Adresse mit einem anderen Treiber anders aussieht
    let single = cards.len() == 1 && saved.len() == 1;
    let apply = |fixed_only: bool| {
        let mut any = false;
        for c in &cards {
            let Some(n) = saved.iter().find(|n| n.mac.eq_ignore_ascii_case(&c.mac)).or(saved.first().filter(|_| single)) else { continue };
            let Some(Ok((ip, bits))) = n.ips.first().map(|i| parse_address(i)) else { continue };
            if fixed_only && n.dhcp {
                continue;
            }
            let dns: Vec<_> = n.dns.iter().filter_map(|d| d.parse().ok()).collect();
            match os::set_address(&c.name, ip, bits, n.gateway.parse().ok(), &dns) {
                Ok(()) => {
                    say!(rep, "Netzwerk {}: Adresse {ip}/{bits} (Gateway {}) vom bisherigen System übernommen", c.name, n.gateway);
                    any = true;
                }
                Err(e) => say!(rep, "Netzwerk {}: {e:#}", c.name),
            }
        }
        any
    };
    let p = ui.progress("Netzwerk wird eingerichtet");
    if apply(true) && wait_for_address(10) {
        return;
    }
    p.set(10.0, &["Warte auf eine IP-Adresse per DHCP (bis zu 25 Sekunden) …"]);
    if !wait_for_address(25) && !saved.is_empty() {
        p.set(60.0, &["Kein DHCP – übernehme die Adresse des bisherigen Systems …"]);
        if apply(false) {
            wait_for_address(10);
        }
    }
}

pub fn network(ui: &Ui, rep: &Report) -> Result<()> {
    let cards = cards();
    let ips = |c: &Nic| if c.v4().is_empty() { "keine Adresse".into() } else { c.v4().join(", ") };
    let rows: Vec<_> = cards.iter().map(|c| vec![c.name.clone(), c.mac.clone(), ips(c)]).collect();
    let picked = match rows.len() {
        0 => bail!(
            "Keine Netzwerkkarte gefunden. Wahrscheinlich fehlt ein Treiber (bei VMs z. B. Intel e1000 statt virtio wählen){}",
            os::missing_card()
        ),
        1 => Some(0),
        _ => ui.choose("Netzwerkkarte wählen", &[], &[("Name", 26), ("MAC", 17), ("Adresse", 22)], &rows),
    };
    let Some(c) = picked.map(|i| &cards[i]) else { return Ok(()) };
    let how = [("Automatisch (DHCP)", String::new()), ("Statische Adresse", String::new()), ("Zurück", String::new())];
    let choice = ui.menu(&format!("Netzwerk: {}", c.name), &[format!("MAC {} · {}", c.mac, ips(c))], &how);
    if choice == Some(0) {
        let p = ui.progress("Netzwerk");
        p.set(10.0, &["Fordere Adresse per DHCP an …"]);
        let r = os::set_dhcp(&c.name);
        let ok = wait_for_address(if r.is_ok() { 10 } else { 0 });
        drop(p);
        if ok {
            ui.message("Netzwerk bereit", &[format!("Adresse: {}", addresses())], false, Some(Duration::from_secs(3)));
            return Ok(());
        }
        if let Err(e) = r {
            say!(rep, "Netzwerk {}: {e:#}", c.name);
        }
        bail!("Keine Adresse per DHCP erhalten. Bitte eine statische Adresse eintragen");
    }
    if choice != Some(1) {
        return Ok(());
    }
    let title = "Statische Adresse";
    let format = ["Format: 192.168.1.50/24 oder 192.168.1.50 255.255.255.0".to_owned()];
    let Some(v) = ui.input(title, &format, "IP-Adresse:", "") else { return Ok(()) };
    let (ip, bits) = parse_address(&v)?;
    let gateway = ui.input(title, &[format!("Adresse {ip}/{bits}")], "Gateway (leer = keins):", "").filter(|g| !g.is_empty());
    let gateway = gateway.map(|g| g.parse().ok().with_context(|| format!("Gateway {g} ist keine IPv4-Adresse"))).transpose()?;
    let dns = ui.input(title, &["Mehrere Server mit Komma trennen".into()], "DNS-Server (leer = keiner):", "").unwrap_or_default();
    let dns: Vec<_> = dns.split([',', ' ']).filter_map(|d| d.parse().ok()).collect();
    os::set_address(&c.name, ip, bits, gateway, &dns)?;
    wait_for_address(5);
    ui.message("Adresse gesetzt", &[format!("Aktuell: {}", addresses())], false, Some(Duration::from_secs(3)));
    Ok(())
}

// ---------- Auftrag ----------

/// Holt zum Auftrag die Sicherung vom Server. `None`: aufgegeben.
pub fn connect(ui: &Ui, rep: &Report, ticket: Ticket) -> Result<Option<Order>> {
    #[derive(Deserialize)]
    struct Info {
        job_id: i64,
        snapshot: Snapshot,
        #[serde(default)]
        volume: String,
    }
    let server = Server::new(&ticket.server, &ticket.fingerprint);
    let client = Client::new(&server.url, &server.fingerprint, format!("restore:{}", ticket.token))?;
    loop {
        let p = ui.progress("Verbinde mit dem Server");
        for n in 1..=10 {
            match client.get_json::<Info>("/api/rescue/info", SHORT) {
                Ok(i) => {
                    ensure!(i.job_id == ticket.job_id && i.snapshot.id == ticket.snapshot_id, "Der Auftrag passt nicht zum Backup");
                    super::sync_clock(&server);
                    return Ok(Some(Order { ticket, source: Source::Server(client), snap: i.snapshot, volume: i.volume }));
                }
                Err(e) => say!(rep, "Server {} nicht erreichbar: {e:#}", server.url),
            }
            p.set(f64::from(n) * 10.0, &[&format!("Versuch {n} von 10 · Netz: {}", addresses())]);
            sleep(Duration::from_secs(6));
        }
        drop(p);
        if ticket.image_vm {
            return Ok(None);
        }
        loop {
            let lines = [
                format!("Der Bastion-Server {} ist nicht erreichbar.", server.url),
                format!("Netz: {}", addresses()),
                String::new(),
                "Die Festplatte wurde nicht verändert.".into(),
            ];
            let items = [
                ("Netzwerk einstellen", "DHCP oder statische IP-Adresse".into()),
                ("Erneut verbinden", String::new()),
                ("Neustart in das bisherige System", "Wiederherstellung abbrechen".into()),
            ];
            match ui.menu("Server nicht erreichbar", &lines, &items) {
                Some(0) => show_error(ui, network(ui, rep)),
                Some(1) => break,
                _ => return Ok(None),
            }
        }
    }
}

pub fn show_error(ui: &Ui, r: Result<()>) {
    if let Err(e) = r {
        ui.message("Fehler", &[format!("{e:#}")], true, None);
    }
}

/// Hauptmenü, wenn auf den Platten kein Auftrag liegt.
pub fn choose(ui: &Ui, rep: &Report) -> Choice {
    ui.set_server(os::configured());
    let mut files = os::find_exports();
    if !has_address() && files.is_empty() {
        let p = ui.progress("Netzwerk wird eingerichtet");
        p.set(0.0, &["Warte auf eine IP-Adresse per DHCP (bis zu 25 Sekunden) …"]);
        let ok = wait_for_address(25);
        drop(p);
        files = os::find_exports(); // USB-Platten melden sich oft erst nach Sekunden
        if !ok && files.is_empty() {
            let lines = ["Es wurde keine IP-Adresse per DHCP zugewiesen.".into(), "Bitte die Netzwerkkarte statisch einrichten.".into()];
            ui.message("Kein DHCP", &lines, true, None);
            show_error(ui, network(ui, rep));
        }
    }
    if has_address() {
        renew(ui, rep, &ui.server());
    }
    loop {
        let found =
            if files.is_empty() { "Exportdatei von einer USB-Platte" } else { &*format!("{} Exportdatei(en) gefunden", files.len()) };
        let items = [
            ("Von Datenträger wiederherstellen", format!("{found}, ohne Server")),
            ("Backup auswählen", "Mit einem Bastion-Administrator anmelden, Rechner und Backup wählen".into()),
            ("Wiederherstellungs-Code eingeben", "Code aus der Weboberfläche (Image wiederherstellen → USB/ISO/PXE)".into()),
            ("Von Netzwerkfreigabe wiederherstellen", "Exportdatei von einem NAS oder Server, ohne Bastion-Server".into()),
            ("Diesen Rechner sichern", "Auf eine Platte, eine Netzwerkfreigabe oder den Bastion-Server".into()),
            ("Netzwerk einstellen", "DHCP oder statische IP-Adresse".into()),
            ("Server-Adresse ändern", format!("Aktuell: {}", ui.server().url)),
            ("Tastatur umschalten", format!("Deutsch ↔ Englisch (US), aktuell {}", ui.keyboard())),
            ("Neustart", "Rechner neu starten".into()),
            ("Beenden", "Eingabeaufforderung für Diagnose".into()),
        ];
        let lines = ["Wiederherstellen oder sichern?".into(), String::new(), format!("Zuletzt: {}", ui.last_line())];
        let order = match ui.menu("Bastion Rettungssystem", &lines, &items) {
            Some(0) => {
                files = os::find_exports(); // Inzwischen kann eine Platte dazugekommen sein
                from_file(ui, &files, None)
            }
            Some(1) => from_login(ui, rep),
            Some(2) => from_code(ui, rep),
            Some(3) => save::exports(ui, rep).and_then(|f| f.map_or(Ok(None), |(share, files)| from_file(ui, &files, Some(share)))),
            Some(4) => save::start(ui, rep).map(|()| None),
            Some(5) => network(ui, rep).map(|()| {
                renew(ui, rep, &ui.server());
                None
            }),
            Some(6) => {
                change_server(ui);
                Ok(None)
            }
            Some(7) => {
                ui.set_keyboard(ui.keyboard() == "DE");
                Ok(None)
            }
            Some(8) => return Choice::Reboot,
            _ => {
                if ui.confirm("Beenden", &["Das Wiederherstellungsprogramm wird beendet.".into()]) {
                    return Choice::Leave;
                }
                Ok(None)
            }
        };
        match order {
            Ok(Some(o)) => return Choice::Order(Box::new(o)),
            Ok(None) => {}
            Err(e) => show_error(ui, Err(e)),
        }
    }
}

fn change_server(ui: &Ui) {
    let old = ui.server();
    let lines = ["Adresse des Bastion-Servers, z. B. https://192.0.2.10:8443".into()];
    let Some(url) = ui.input("Server-Adresse", &lines, "Adresse:", &old.url) else { return };
    let lines = ["SHA-256-Fingerabdruck des Server-Zertifikats".into(), "(Enter = unverändert lassen)".into()];
    let print = ui.input("Zertifikat", &lines, "Fingerabdruck:", &old.fingerprint).unwrap_or(old.fingerprint);
    ui.set_server(Server::new(&url, &print));
}

fn known_server(ui: &Ui) -> Result<(Server, Client)> {
    let s = ui.server();
    ensure!(!s.url.is_empty(), "zuerst die Server-Adresse eintragen");
    let c = Client::new(&s.url, &s.fingerprint, String::new())?;
    Ok((s, c))
}

fn from_code(ui: &Ui, rep: &Report) -> Result<Option<Order>> {
    let (server, c) = known_server(ui)?;
    let lines = ["Den 8-stelligen Code aus der Weboberfläche eingeben.".into()];
    let Some(code) = ui.input("Wiederherstellungs-Code", &lines, "Code:", "") else { return Ok(None) };
    redeem(ui, rep, server, &c, &code)
}

fn redeem(ui: &Ui, rep: &Report, server: Server, c: &Client, code: &str) -> Result<Option<Order>> {
    #[derive(Deserialize)]
    struct Info {
        token: String,
        job_id: i64,
        snapshot: Snapshot,
    }
    let code = code.replace(' ', "").to_uppercase();
    let i: Option<Info> = c.post("/api/rescue/code", &json!({"code": code}), SHORT).context("Code nicht akzeptiert")?;
    let i = i.context("leere Antwort")?;
    let Server { url, fingerprint } = server;
    let ticket = Ticket { server: url, fingerprint, token: i.token, job_id: i.job_id, snapshot_id: i.snapshot.id, ..Ticket::default() };
    connect(ui, rep, ticket)
}

/// Öffnet eine Exportdatei. Ein Netz braucht das nicht.
fn from_file(ui: &Ui, files: &[super::Export], share: Option<save::Folder>) -> Result<Option<Order>> {
    let hint = "keine Exportdatei (*.bastion) gefunden. Datenträger anschließen und die Datei ins Hauptverzeichnis oder in einen Ordner darin legen";
    ensure!(!files.is_empty(), hint);
    let text = |p: Option<&std::ffi::OsStr>| p.unwrap_or_default().to_string_lossy().into_owned();
    let row =
        |f: &super::Export| vec![text(f.path.file_name()), human(f.size as i64), text(f.path.parent().map(std::path::Path::as_os_str))];
    let rows: Vec<_> = files.iter().map(row).collect();
    let cols = [("Datei", 44), ("Größe", 11), ("Ordner", 18)];
    let Some(f) = ui.choose("Exportdatei wählen", &[], &cols, &rows).map(|i| &files[i]) else { return Ok(None) };
    let pass = if is_public(&f.path) { Some(String::new()) } else { ui.password("Exportdatei", "Passwort der Datei:") };
    let Some(pass) = pass else { return Ok(None) };
    let mut file = Reader::open(&f.path.to_string_lossy(), &pass)?;
    let (snap, mut volume) = (std::mem::take(&mut file.snapshot), file.info.volume.clone());
    match &*snap.kind {
        "image" => {
            super::os::supports(&snap.os).with_context(|| snap.hostname.clone())?;
        }
        "vm" if volume.is_empty() => {
            let vms: Vec<_> = snap.volumes.iter().map(|v| (v.key.clone(), v.bytes)).collect();
            let Some(v) = choose_vm(ui, &vms) else { return Ok(None) };
            volume = v;
        }
        "vm" => {}
        _ => bail!("die Datei enthält nur Dateien und Ordner, kein ganzes System. Bitte auf einem Bastion-Server importieren"),
    }
    let unsure = "es lässt sich nicht feststellen, auf welchem Datenträger die Datei liegt. Damit er nicht überschrieben wird, bitte eine USB-Platte verwenden";
    ensure!(share.is_some() || !f.disks.is_empty(), unsure);
    if !super::server_time(ui) {
        clock::guess(file.info.zones.clone());
    }
    let source = Source::File { file: Box::new(file), disks: f.disks.clone(), _share: share };
    Ok(Some(Order { ticket: Ticket::default(), source, snap, volume }))
}

fn choose_vm(ui: &Ui, vms: &[(String, i64)]) -> Option<String> {
    let rows: Vec<_> = vms.iter().map(|(n, size)| vec![n.clone(), human(*size)]).collect();
    let lines = ["Ihre Platten werden auf die Datenträger dieses Rechners geschrieben.".into()];
    ui.choose("VM wählen", &lines, &[("VM", 30), ("Größe", 12)], &rows).map(|i| vms[i].0.clone())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Machine {
    id: String,
    hostname: String,
    #[serde(deserialize_with = "nullable")]
    os_version: String,
    /// Modell und Seriennummer, fehlt bei älteren Servern.
    #[serde(deserialize_with = "nullable")]
    device: String,
    last_backup: i64,
    /// Fehlt bei älteren Servern.
    last_image: Option<i64>,
    #[serde(deserialize_with = "nullable")]
    macs: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    vms: Vec<Vm>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Vm {
    id: String,
    name: String,
    last_backup: i64,
    macs: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Row {
    #[serde(alias = "snapshot_id")]
    id: String,
    time: i64,
    kind: String,
    plan_name: String,
    note: String,
    #[serde(alias = "size")]
    bytes: i64,
}

/// Ein Rechner oder eine VM mit Backups.
struct Entry {
    name: String,
    system: String,
    last: i64,
    agent: String,
    vm: Option<String>,
    /// Es ist der Rechner, auf dem das Rettungssystem läuft.
    own: bool,
}

fn plain_mac(m: &str) -> String {
    m.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_lowercase()
}

/// Alles, wovon es Backups gibt, dieser Rechner zuerst.
fn entries(machines: &[Machine], own: &[String]) -> Vec<Entry> {
    let is_own = |macs: &[String]| macs.iter().any(|m| own.contains(&plain_mac(m)));
    let mut out = vec![];
    for m in machines {
        let (name, agent) = (m.hostname.clone(), m.id.clone());
        let twin = machines.iter().any(|o| o.id != m.id && o.hostname.eq_ignore_ascii_case(&m.hostname));
        // Bei gleichnamigen zählt das Gerät, das Betriebssystem ist oft dasselbe
        let system = if twin && !m.device.is_empty() { &m.device } else { &m.os_version }.clone();
        out.push(Entry { name, system, agent, last: m.last_image.unwrap_or(m.last_backup), vm: None, own: is_own(&m.macs) });
        out.extend(m.vms.iter().map(|v| Entry {
            name: v.name.clone(),
            system: format!("VM auf {}", m.hostname),
            last: v.last_backup,
            agent: m.id.clone(),
            vm: Some(v.id.clone()),
            own: is_own(&v.macs),
        }));
    }
    out.retain(|e| e.last > 0);
    out.sort_by_cached_key(|e| (!e.own, e.name.to_lowercase(), e.system.to_lowercase()));
    out
}

/// Backups eines Eintrags, das neueste zuerst.
fn backups(c: &Client, e: &Entry) -> Result<Vec<Row>> {
    if let Some(vm) = &e.vm {
        #[derive(Deserialize)]
        struct Found {
            #[serde(deserialize_with = "nullable")]
            backups: Vec<Row>,
        }
        return Ok(c.get_json::<Found>(&format!("/api/agents/{}/vms/{vm}", e.agent), SHORT)?.backups);
    }
    let mut all: Vec<Row> = c.get_json::<Option<_>>(&format!("/api/snapshots?agent={}", e.agent), SHORT)?.unwrap_or_default();
    all.retain(|s| s.kind == "image");
    Ok(all)
}

pub fn day(t: i64) -> String {
    clock::local(jiff::Timestamp::from_second(t).unwrap_or_default()).strftime("%d.%m.%Y %H:%M").to_string()
}

/// Meldet einen Benutzer an, zum Sichern mit `backup`.
pub fn login(ui: &Ui, hint: &str, backup: bool) -> Result<Option<(Server, Client)>> {
    const TITLE: &str = "Anmeldung";
    let (server, c) = known_server(ui)?;
    let Some(name) = ui.input(TITLE, &[hint.into()], "Benutzer:", "admin") else { return Ok(None) };
    let Some(password) = ui.password(TITLE, "Passwort:") else { return Ok(None) };
    #[derive(Deserialize)]
    struct Login {
        #[serde(alias = "Token")]
        token: String,
    }
    let login: Option<Login> = c
        .post("/api/rescue/login", &json!({"name": name, "password": password, "backup": backup}), SHORT)
        .context("Anmeldung fehlgeschlagen")?;
    let c = Client::new(&server.url, &server.fingerprint, format!("session:{}", login.context("leere Antwort")?.token))?;
    Ok(Some((server, c)))
}

/// Anmelden, Rechner und Sicherung auswählen. Der Server legt dafür einen
/// Auftrag an.
fn from_login(ui: &Ui, rep: &Report) -> Result<Option<Order>> {
    let hint = "Anmelden mit einem Bastion-Benutzer (Rolle Administrator oder Restore-Operator).";
    let Some((server, c)) = login(ui, hint, false)? else { return Ok(None) };
    let machines: Vec<Machine> = c.get_json::<Option<_>>("/api/agents", SHORT)?.unwrap_or_default();
    let own: Vec<_> = cards().iter().map(|n| plain_mac(&n.mac)).collect();
    let list = entries(&machines, &own);
    ensure!(!list.is_empty(), "keine Rechner mit Backups vorhanden");
    let row = |e: &Entry| {
        let system = if e.own { format!("dieser Rechner · {}", e.system) } else { e.system.clone() };
        vec![e.name.clone(), system, day(e.last)]
    };
    let rows: Vec<_> = list.iter().map(row).collect();
    let left = Side { title: "Rechner und VMs", cols: &[("Name", 24), ("System", 44), ("Letztes Backup", 16)], empty: "" };
    let cols = [("Zeitpunkt", 16), ("Größe", 11), ("Plan oder Notiz", 24)];
    let right = Side { title: "Backups von", cols: &cols, empty: "Kein Backup, das sich hier wiederherstellen lässt" };
    let mut found: HashMap<usize, Vec<Row>> = HashMap::new();
    let load = |i: usize| {
        let snaps = backups(&c, &list[i])?;
        let plan = |s: &Row| {
            if !s.note.is_empty() {
                s.note.clone()
            } else if s.plan_name.is_empty() {
                "manuell".into()
            } else {
                s.plan_name.clone()
            }
        };
        let rows = snaps.iter().map(|s| vec![day(s.time), human(s.bytes), plan(s)]).collect();
        found.insert(i, snaps);
        Ok(rows)
    };
    let Some((i, j)) = ui.explore("Backup wählen", &left, &rows, &right, load) else { return Ok(None) };
    let (e, s) = (&list[i], &found[&i][j]);
    let mut body = json!({"agent_id": e.agent, "mode": "media"});
    if let Some(vm) = &e.vm {
        // Im Backup steht der Name, den die VM damals hatte
        let d: Value = c.get_json(&format!("/api/snapshots/{}", s.id), SHORT)?;
        let v = d["volumes"].as_array().into_iter().flatten().find(|v| v["fs"] == "hyperv" && v["root"] == **vm);
        body["volume"] = v.context("Das Backup enthält die VM nicht")?["key"].clone();
    }
    #[derive(Deserialize)]
    struct Made {
        job_id: i64,
        code: String,
    }
    let made: Option<Made> = c.post(&format!("/api/snapshots/{}/restore-image", s.id), &body, SHORT).context("Auftrag anlegen")?;
    let made = made.context("leere Antwort")?;
    say!(rep, "Auftrag {} angelegt: {} vom {}", made.job_id, e.name, day(s.time));
    let plain = Client::new(&server.url, &server.fingerprint, String::new())?;
    redeem(ui, rep, server, &plain, &made.code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_first() {
        let all = json!([
            {"id": "1", "hostname": "Anna", "last_backup": 5, "os_version": null, "macs": null, "vms": null},
            {"id": "2", "hostname": "host", "last_backup": 9, "last_image": 0, "macs": ["02:00:00:00:00:01"],
             "vms": [{"id": "v", "name": "Mail", "last_backup": 9, "macs": ["0200000000AA"]}, {"id": "w", "name": "neu"}]},
            {"id": "3", "hostname": "zoe", "last_backup": 7, "last_image": 7, "macs": ["02-00-00-00-00-BB"]},
        ]);
        let all: Vec<Machine> = serde_json::from_value(all).unwrap();
        let names = |own: &[&str]| {
            let own: Vec<_> = own.iter().map(|m| plain_mac(m)).collect();
            entries(&all, &own).into_iter().map(|e| (e.name, e.own)).collect::<Vec<_>>()
        };
        let list = |l: [(&str, bool); 3]| l.map(|(n, o)| (n.to_owned(), o)).to_vec();
        assert_eq!(names(&[]), list([("Anna", false), ("Mail", false), ("zoe", false)]));
        assert_eq!(names(&["02:00:00:00:00:bb"]), list([("zoe", true), ("Anna", false), ("Mail", false)]));
        assert_eq!(names(&["02:00:00:00:00:aa"])[0], ("Mail".to_owned(), true));
    }

    #[test]
    fn same_name() {
        let all = json!([
            {"id": "1", "hostname": "PC", "last_backup": 5, "os_version": "Windows 11", "device": "Modell A, S1"},
            {"id": "2", "hostname": "pc", "last_backup": 6, "os_version": "Windows 11", "device": null},
            {"id": "3", "hostname": "allein", "last_backup": 7, "os_version": "Debian 13", "device": "Modell B, S2"},
        ]);
        let all: Vec<Machine> = serde_json::from_value(all).unwrap();
        let mut systems: Vec<_> = entries(&all, &[]).into_iter().map(|e| e.system).collect();
        systems.sort();
        assert_eq!(systems, ["Debian 13", "Modell A, S1", "Windows 11"]);
    }

    #[test]
    fn address() {
        let ok = |s: &str| parse_address(s).ok().map(|(ip, n)| format!("{ip}/{n}"));
        assert_eq!(ok("192.0.2.50/25").as_deref(), Some("192.0.2.50/25"));
        assert_eq!(ok("192.0.2.5 255.255.0.0").as_deref(), Some("192.0.2.5/16"));
        assert_eq!(ok(" 192.0.2.99 ").as_deref(), Some("192.0.2.99/24"));
        assert_eq!(["192.0.2.9/33", "300.1.1.1", "192.0.2.9 255.0.255.0", ""].map(ok), [None, None, None, None]);
    }
}
