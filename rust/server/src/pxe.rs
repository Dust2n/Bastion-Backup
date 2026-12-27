//! Rettungssysteme über das Netz starten.
//!
//! Ein Proxy-DHCP nennt den Rechnern nur, wovon sie starten sollen. Adressen
//! vergibt weiter der vorhandene DHCP-Server. iPXE kommt über TFTP, danach
//! laufen Menü und Rettungssysteme über HTTP: iPXE kann den Fingerabdruck
//! des Servers nicht prüfen.

use crate::http::{App, Reply, Req, fail, file, public};
use crate::rescue::{self, linux_ready, winpe_ready};
use crate::state::Server;
use anyhow::{Context, Result};
use axum::Router;
use axum::response::IntoResponse;
use axum::routing::MethodFilter as M;
use socket2::{Domain, Socket, Type};
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::thread;
use std::time::Duration;

const HTTP: u16 = 8080;
const LOADERS: [&str; 3] = ["wimboot", "ipxe.efi", "undionly.kpxe"];
const SYSTEMS: [&str; 5] = ["winpe.wim", "winpe-bcd", "winpe-boot.sdi", "linux-vmlinuz", "linux-initrd.img"];

pub fn enabled(s: &Server) -> bool {
    s.pxe || s.db.setting("pxe_enabled", "") == "1"
}

/// Eingestellte Adresse oder die, über die der Server andere Netze erreicht.
fn address(s: &Server) -> Result<Ipv4Addr> {
    let set = s.db.setting("pxe_ip", "");
    if !set.is_empty() {
        return set.parse().context("PXE: Einstellung „IP-Adresse für PXE“ ist keine IPv4-Adresse");
    }
    // verschickt nichts, sucht nur den Weg
    let find = || -> std::io::Result<SocketAddr> {
        let u = UdpSocket::bind("0.0.0.0:0")?;
        u.connect("192.0.2.1:9")?;
        u.local_addr()
    };
    match find() {
        Ok(SocketAddr::V4(a)) if !a.ip().is_loopback() => Ok(*a.ip()),
        _ => anyhow::bail!("PXE: keine IPv4-Adresse gefunden, bitte „IP-Adresse für PXE“ einstellen"),
    }
}

/// Startet die Dienste, wenn sie eingeschaltet sind. Liefert, was über HTTP
/// zu haben ist.
pub fn start(s: &App) -> Result<Option<(SocketAddr, Router)>> {
    if !enabled(s) {
        return Ok(None);
    }
    let ip = address(s)?;
    let dhcp = s.db.setting("pxe_dhcp", "1") == "1";
    log!("PXE aktiv auf {ip} (TFTP 69, HTTP {HTTP}, Proxy-DHCP {})", if dhcp { "an" } else { "aus" });
    spawn(s, "TFTP", 69, tftp);
    if dhcp {
        spawn(s, "Proxy-DHCP", 67, move |s, u| proxy_dhcp(s, u, ip, 67));
        spawn(s, "Proxy-DHCP", 4011, move |s, u| proxy_dhcp(s, u, ip, 4011));
    }
    let app = Router::new().route("/pxe/{name}", public(M::GET, fetch)).with_state(s.clone());
    Ok(Some((([0, 0, 0, 0], HTTP).into(), app)))
}

/// Ein Dienst, dessen Port belegt ist, hält die anderen nicht auf.
fn spawn(s: &App, what: &'static str, port: u16, f: impl FnOnce(&App, &UdpSocket) -> Result<()> + Send + 'static) {
    let s = s.clone();
    thread::spawn(move || {
        let run = || {
            let u = bind((Ipv4Addr::UNSPECIFIED, port).into())?;
            // damit er das Ende des Servers bemerkt
            u.set_read_timeout(Some(Duration::from_secs(1)))?;
            f(&s, &u)
        };
        if let Err(e) = run() {
            log!("{what} auf Port {port}: {e:#}");
        }
    });
}

/// Erlaubt mehrere Anschlüsse am selben Port: einer empfängt, einer sendet.
fn bind(at: SocketAddr) -> Result<UdpSocket> {
    let u = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    u.set_reuse_address(true)?;
    u.bind(&at.into())?;
    Ok(u.into())
}

/// Das nächste Paket, `None` am Ende des Servers.
fn receive<'a>(s: &Server, u: &UdpSocket, buf: &'a mut [u8]) -> Result<Option<(&'a [u8], SocketAddr)>> {
    loop {
        if s.stopping() {
            return Ok(None);
        }
        match u.recv_from(buf) {
            Ok((n, from)) => return Ok(Some((&buf[..n], from))),
            Err(e)
                if [ErrorKind::WouldBlock, ErrorKind::TimedOut, ErrorKind::Interrupted, ErrorKind::ConnectionRefused]
                    .contains(&e.kind()) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

// ---------- HTTP ----------

fn fetch(s: &App, r: &Req, (): &()) -> Reply {
    match r.param("name") {
        "boot.ipxe" => Ok(menu(s, address(s)?).into_response()),
        n if SYSTEMS.contains(&n) => rescue::part(s, r, n),
        n if LOADERS.contains(&n) => file(r, &s.path(&["pxe", n]), None),
        _ => fail(404, "404 page not found"),
    }
}

/// Bietet nur an, was auf diesem Server vollständig ist.
fn menu(s: &Server, ip: Ipv4Addr) -> String {
    let base = format!("http://{ip}:{HTTP}/pxe");
    let (server, fp) = (s.public_url(), s.fingerprint());
    let winpe = match winpe_ready(s) {
        true => "item winpe  Nur Windows (WinPE)",
        false => "item --gap Windows (WinPE): nicht bereit, Rettungssystem auf dem Server neu bauen",
    };
    let linux = match linux_ready() {
        true => "item linux  Linux und Windows sichern oder wiederherstellen",
        false => "item --gap Linux und Windows: Rettungssystem fehlt auf dem Server",
    };
    format!(
        "#!ipxe
dhcp
menu Bastion Wiederherstellung
item --gap Server: {server}
{winpe}
{linux}
item local  Von Festplatte starten
choose --default local --timeout 30000 target && goto ${{target}}
:winpe
kernel {base}/wimboot
initrd -n BCD {base}/winpe-bcd BCD
initrd -n boot.sdi {base}/winpe-boot.sdi boot.sdi
initrd -n boot.wim {base}/winpe.wim boot.wim
boot
:linux
kernel {base}/linux-vmlinuz bastion.server={server} bastion.fp={fp} quiet
initrd {base}/linux-initrd.img
boot
:local
exit
"
    )
}

// ---------- Proxy-DHCP ----------

fn proxy_dhcp(s: &App, u: &UdpSocket, ip: Ipv4Addr, port: u16) -> Result<()> {
    // Ein Rundruf geht über die Karte, zu der die Absenderadresse gehört. Ohne
    // sie nähme das System die Karte zum Internet. Auf Port 4011 würde ein
    // solcher Anschluss aber auch die Anfragen abfangen.
    let own;
    let out = if port == 67 {
        own = bind((ip, port).into())?;
        own.set_broadcast(true)?;
        &own
    } else {
        u
    };
    let (mut buf, mut failed) = ([0; 1500], String::new());
    while let Some((req, from)) = receive(s, u, &mut buf)? {
        let Some(answer) = reply(req, ip, port) else { continue };
        // Auf Port 67 hat der Rechner noch keine Adresse
        let to = if port == 67 { (Ipv4Addr::BROADCAST, 68).into() } else { from };
        let e = out.send_to(&answer, to).err().map(|e| e.to_string()).unwrap_or_default();
        if !e.is_empty() && e != failed {
            log!("Proxy-DHCP auf Port {port}: Antwort nicht gesendet: {e}");
        }
        failed = e;
    }
    Ok(())
}

const COOKIE: [u8; 4] = [0x63, 0x82, 0x53, 0x63];

fn options(mut b: &[u8]) -> HashMap<u8, &[u8]> {
    let mut out = HashMap::new();
    while let [code, rest @ ..] = b {
        b = rest;
        match (*code, rest) {
            (0, _) => {}
            (255, _) | (_, []) => break,
            (_, [len, rest @ ..]) => {
                let Some((v, rest)) = rest.split_at_checked(*len as usize) else { break };
                out.insert(*code, v);
                b = rest;
            }
        }
    }
    out
}

/// Antwort an einen Rechner, der vom Netz starten will.
fn reply(req: &[u8], ip: Ipv4Addr, port: u16) -> Option<Vec<u8>> {
    if req.len() < 240 || req[0] != 1 || req[236..240] != COOKIE {
        return None;
    }
    let o = options(&req[240..]);
    let get = |code: u8| o.get(&code).copied().unwrap_or_default();
    if !get(60).starts_with(b"PXEClient") {
        return None;
    }
    let kind = match (get(53), port) {
        ([1], 67) => 2,   // Suche → Angebot
        ([3], 4011) => 5, // Anfrage → Bestätigung
        _ => return None,
    };
    let boot = match get(93) {
        _ if get(77) == b"iPXE" => format!("http://{ip}:{HTTP}/pxe/boot.ipxe"),
        [0, 6 | 7 | 9 | 10] => "ipxe.efi".into(),
        _ => "undionly.kpxe".into(),
    };
    let mut r = vec![0; 240];
    (r[0], r[1], r[2]) = (2, req[1], req[2]);
    // Nummer der Anfrage, Merkmale, Adresse und Netzwerkkarte des Rechners
    for part in [4..8, 10..12, 12..16, 28..44] {
        r[part.clone()].copy_from_slice(&req[part]);
    }
    r[20..24].copy_from_slice(&ip.octets());
    r[108..108 + boot.len()].copy_from_slice(boot.as_bytes());
    r[236..].copy_from_slice(&COOKIE);
    // 43: Datei sofort starten, ohne weiter nach Servern zu suchen
    for (code, v) in [(53, &[kind][..]), (54, &ip.octets()), (60, b"PXEClient"), (43, &[6, 1, 8, 255]), (97, get(97))] {
        if !v.is_empty() {
            r.extend([code, v.len() as u8]);
            r.extend(v);
        }
    }
    r.push(255);
    Some(r)
}

// ---------- TFTP ----------

fn error(code: u8, text: &str) -> Vec<u8> {
    [&[0, 5, 0, code], text.as_bytes(), &[0]].concat()
}

/// Gibt iPXE heraus, sonst nichts. Jede Übertragung hat ihren eigenen Port.
fn tftp(s: &App, u: &UdpSocket) -> Result<()> {
    const AT_ONCE: usize = 64;
    let active = Arc::new(AtomicUsize::new(0));
    let mut buf = [0; 1500];
    while let Some((req, from)) = receive(s, u, &mut buf)? {
        let [0, 1, rest @ ..] = req else { continue };
        let words: Vec<String> = rest.split(|b| *b == 0).map(|w| String::from_utf8_lossy(w).into_owned()).collect();
        let name = words[0].rsplit(['/', '\\']).next().unwrap_or("").to_owned();
        if !LOADERS.contains(&&*name) || active.load(SeqCst) >= AT_ONCE {
            let _ = u.send_to(&error(1, "File not found"), from);
            continue;
        }
        let (path, active) = (s.path(&["pxe", &name]), active.clone());
        active.fetch_add(1, SeqCst);
        thread::spawn(move || {
            let sent = File::open(&path).map_err(Into::into).and_then(|f| transfer(f, &words[1..], from));
            if let Err(e) = sent {
                log!("TFTP {name} an {}: {e:#}", from.ip());
            }
            active.fetch_sub(1, SeqCst);
        });
    }
    Ok(())
}

fn transfer(mut f: File, words: &[String], to: SocketAddr) -> Result<()> {
    let u = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    u.connect(to)?;
    // Schickt so lange, bis der Rechner dieses Stück bestätigt
    let send = |packet: &[u8], block: u16| -> Result<()> {
        let mut buf = [0; 600];
        for _ in 0..6 {
            u.send(packet)?;
            let end = std::time::Instant::now() + Duration::from_secs(2);
            while let Some(left) = end.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero()) {
                u.set_read_timeout(Some(left))?;
                match u.recv(&mut buf) {
                    Ok(n) if n >= 4 && buf[..4] == [0, 4, (block >> 8) as u8, block as u8] => return Ok(()),
                    Ok(n) if n >= 2 && buf[..2] == [0, 5] => anyhow::bail!("vom Rechner abgebrochen"),
                    Ok(_) => {}
                    Err(e) if [ErrorKind::WouldBlock, ErrorKind::TimedOut].contains(&e.kind()) => break,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        anyhow::bail!("keine Antwort")
    };
    let (mut size, mut accepted) = (512, vec![]);
    // Nach der Übertragungsart stehen die Wünsche paarweise
    for pair in words.get(1..).unwrap_or_default().as_chunks::<2>().0 {
        let (key, value) = (pair[0].to_lowercase(), pair[1].parse::<usize>());
        let value = match (&*key, value) {
            ("blksize", Ok(n)) if n >= 8 => {
                size = n.min(1428); // passt ungeteilt durch jedes Netz
                size as u64
            }
            ("tsize", Ok(_)) => f.metadata()?.len(),
            _ => continue,
        };
        accepted.extend(format!("{key}\0{value}\0").bytes());
    }
    if !accepted.is_empty() {
        send(&[&[0, 6][..], &accepted].concat(), 0)?;
    }
    let mut block = 1u16;
    loop {
        let mut data = vec![0, 3, (block >> 8) as u8, block as u8];
        let n = f.by_ref().take(size as u64).read_to_end(&mut data)?;
        send(&data, block)?;
        if n < size {
            return Ok(());
        }
        block = block.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

    fn request(kind: u8, extra: &[u8]) -> Vec<u8> {
        let mut r = vec![0; 240];
        (r[0], r[1], r[2]) = (1, 1, 6);
        r[4..8].copy_from_slice(b"abcd");
        r[236..].copy_from_slice(&COOKIE);
        r.extend([53, 1, kind, 60, 9]);
        r.extend(b"PXEClient");
        r.extend(extra);
        r.push(255);
        r
    }

    fn boot(r: &[u8]) -> String {
        String::from_utf8(r[108..236].iter().copied().take_while(|b| *b != 0).collect()).unwrap()
    }

    #[test]
    fn answers_only_network_boot() {
        let r = reply(&request(1, &[93, 2, 0, 7]), IP, 67).unwrap();
        assert_eq!((boot(&r), &r[4..8], &r[20..24]), ("ipxe.efi".into(), &b"abcd"[..], &[192, 0, 2, 1][..]));
        assert_eq!(options(&r[240..])[&53], [2]);
        assert_eq!(boot(&reply(&request(1, &[93, 2, 0, 0]), IP, 67).unwrap()), "undionly.kpxe");
        let r = reply(&request(3, b"\x4d\x04iPXE"), IP, 4011).unwrap();
        assert_eq!((boot(&r), options(&r[240..])[&53]), ("http://192.0.2.1:8080/pxe/boot.ipxe".into(), &[5][..]));
        assert!(reply(&request(1, &[]), IP, 4011).is_none() && reply(&request(3, &[]), IP, 67).is_none());
        let mut other = request(1, &[]);
        other[245] = b'X';
        assert!(reply(&other, IP, 67).is_none() && reply(&[1; 100], IP, 67).is_none());
        // abgeschnittene Angabe am Ende
        assert!(options(&[53, 9, 1]).is_empty() && options(&[53]).is_empty());
    }

    #[test]
    fn transfers_files() {
        let path = std::env::temp_dir().join(format!("bastion-tftp-{}", std::process::id()));
        let want: Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
        std::fs::write(&path, &want).unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (to, f) = (client.local_addr().unwrap(), File::open(&path).unwrap());
        let words = ["octet", "blksize", "1000", "tsize", "0"].map(str::to_owned);
        let server = thread::spawn(move || transfer(f, &words, to).unwrap());
        let (mut got, mut buf) = (Vec::<u8>::new(), [0; 2000]);
        let (n, from) = client.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"\0\x06blksize\x001000\0tsize\x003000\0");
        client.send_to(&[0, 4, 0, 0], from).unwrap();
        loop {
            let (n, from) = client.recv_from(&mut buf).unwrap();
            got.extend(&buf[4..n]);
            client.send_to(&[0, 4, buf[2], buf[3]], from).unwrap();
            if n < 1004 {
                break;
            }
        }
        server.join().unwrap();
        assert!(got == want);
        std::fs::remove_file(path).unwrap();
    }
}
