//! Das Rettungssystem über das Netz starten.
//!
//! Ein Proxy-DHCP nennt den Rechnern nur, wovon sie starten sollen. Adressen
//! vergibt weiter der vorhandene DHCP-Server. Der Starter kommt über TFTP, das
//! Rettungssystem über HTTP: Er kann den Fingerabdruck des Servers nicht
//! prüfen, und TFTP ist für so viele Daten zu langsam.
//!
//! UEFI startet das signierte GRUB von Debian, auch mit Secure Boot. Im alten
//! BIOS-Modus findet GRUB den Server nicht, wenn ein anderer die Adressen
//! vergibt. Dort startet iPXE.

use crate::http::{App, Reply, Req, fail, file, public};
use crate::rescue;
use crate::state::{Server, lock};
use anyhow::{Context, Result};
use axum::Router;
use axum::response::IntoResponse;
use axum::routing::MethodFilter as M;
use axum_server::Handle;
use serde_json::{Value, json};
use socket2::{Domain, Socket, Type};
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const HTTP: u16 = 8080;
/// Für UEFI, was dieser nachlädt, und für das alte BIOS.
const LOADERS: [&str; 3] = [UEFI, "grubx64.efi", BIOS];
const UEFI: &str = "shimx64.efi";
const BIOS: &str = "undionly.kpxe";
const GRUB: &str = "grub.cfg";
const IPXE: &str = "boot.ipxe";

/// Die laufenden Dienste.
#[derive(Default)]
pub struct Services(Mutex<Running>);

#[derive(Default)]
struct Running {
    /// Adresse und ob Proxy-DHCP dabei ist. `None`: aus oder ohne Adresse.
    set: Option<(Ipv4Addr, bool)>,
    end: Arc<AtomicBool>,
    http: Option<Handle<SocketAddr>>,
    threads: Vec<JoinHandle<()>>,
    errors: Vec<String>,
}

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

/// Bringt die Dienste auf den Stand der Einstellungen. Ein Dienst, dessen Port
/// belegt ist, hält die anderen nicht auf.
pub fn apply(s: &App) {
    let mut now = lock(&s.pxe_services.0);
    let mut errors = vec![];
    let ip = enabled(s).then(|| address(s)).transpose().unwrap_or_else(|e| {
        errors.push(format!("{e:#}"));
        None
    });
    let set = ip.map(|ip| (ip, s.db.setting("pxe_dhcp", "1") == "1"));
    if set == now.set && now.errors.is_empty() && errors.is_empty() {
        return;
    }
    now.halt();
    *now = Running { set, errors, ..Default::default() };
    if let Some((ip, dhcp)) = set {
        now.start(s, ip, dhcp);
        log!("PXE aktiv auf {ip} (TFTP 69, HTTP {HTTP}, Proxy-DHCP {})", if dhcp { "an" } else { "aus" });
    }
    now.errors.iter().for_each(|e| log!("{e}"));
}

pub fn stop(s: &Server) {
    lock(&s.pxe_services.0).halt();
}

impl Running {
    fn halt(&mut self) {
        self.end.store(true, SeqCst);
        if let Some(h) = self.http.take() {
            h.shutdown();
        }
        self.threads.drain(..).for_each(|t| _ = t.join());
    }

    fn start(&mut self, s: &App, ip: Ipv4Addr, dhcp: bool) {
        match http(s) {
            Ok(h) => self.http = Some(h),
            Err(e) => self.errors.push(format!("PXE über HTTP auf Port {HTTP}: {e:#}")),
        }
        self.spawn(s, "TFTP", 69, tftp);
        if dhcp {
            self.spawn(s, "Proxy-DHCP", 67, move |_, end, u| proxy_dhcp(end, u, ip, 67));
            self.spawn(s, "Proxy-DHCP", 4011, move |_, end, u| proxy_dhcp(end, u, ip, 4011));
        }
        if !rescue::linux_ready() || LOADERS.iter().any(|n| !loader(n).is_ok_and(|p| p.is_file())) {
            self.errors.push("Das Rettungssystem fehlt im Server-Paket".into());
        }
    }

    fn spawn(
        &mut self,
        s: &App,
        what: &'static str,
        port: u16,
        f: impl FnOnce(&App, &AtomicBool, &UdpSocket) -> Result<()> + Send + 'static,
    ) {
        let open = || {
            let u = bind((Ipv4Addr::UNSPECIFIED, port).into())?;
            // damit er das Ende bemerkt
            u.set_read_timeout(Some(Duration::from_millis(500)))?;
            anyhow::Ok(u)
        };
        match open() {
            Ok(u) => {
                let (s, end) = (s.clone(), self.end.clone());
                self.threads.push(thread::spawn(move || {
                    if let Err(e) = f(&s, &end, &u) {
                        log!("{what} auf Port {port}: {e:#}");
                    }
                }));
            }
            Err(e) => self.errors.push(format!("{what} auf Port {port}: {e:#}")),
        }
    }
}

fn http(s: &App) -> Result<Handle<SocketAddr>> {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, HTTP))?;
    let app = Router::new().route("/pxe/{name}", public(M::GET, fetch)).with_state(s.clone());
    let handle = Handle::new();
    // Gehört zur Laufzeit des Servers, auch wenn das Speichern ihn startet
    let runtime = tokio::runtime::Handle::current();
    let _inside = runtime.enter();
    let mut server = axum_server::from_tcp(listener)?.handle(handle.clone());
    // GRUB erkennt „Content-Length“ nur in dieser Schreibweise
    server.http_builder().http1().title_case_headers(true);
    runtime.spawn(async move {
        if let Err(e) = server.serve(app.into_make_service_with_connect_info::<SocketAddr>()).await {
            log!("PXE über HTTP: {e}");
        }
    });
    Ok(handle)
}

pub fn status(s: &Server) -> Value {
    let now = lock(&s.pxe_services.0);
    json!({"on": enabled(s), "ip": now.set.map(|x| x.0), "errors": now.errors})
}

/// Erlaubt mehrere Anschlüsse am selben Port: einer empfängt, einer sendet.
fn bind(at: SocketAddr) -> Result<UdpSocket> {
    let u = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    u.set_reuse_address(true)?;
    u.bind(&at.into())?;
    Ok(u.into())
}

/// Das nächste Paket, `None` am Ende des Dienstes.
fn receive<'a>(end: &AtomicBool, u: &UdpSocket, buf: &'a mut [u8]) -> Result<Option<(&'a [u8], SocketAddr)>> {
    loop {
        if end.load(SeqCst) {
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

fn loader(name: &str) -> Result<PathBuf> {
    Ok(rescue::supplied("linux")?.join("pxe").join(name))
}

fn fetch(s: &App, r: &Req, (): &()) -> Reply {
    match r.param("name") {
        IPXE => Ok(config(s, address(s)?, true)?.into_response()),
        n if [rescue::KERNEL, rescue::INITRD].contains(&n) => rescue::part(s, r, n),
        n if LOADERS.contains(&n) => file(r, &loader(n)?, None),
        _ => fail(404, "404 page not found"),
    }
}

/// Startet das Rettungssystem ohne Rückfrage.
fn config(s: &Server, ip: Ipv4Addr, ipxe: bool) -> Result<String> {
    // Den Namen des Servers kennt ein Netz ohne DNS nicht
    let server = match s.db.setting("public_url", "") {
        u if u.is_empty() => format!("https://{ip}:{}", s.port),
        _ => s.public_url(),
    };
    let args = rescue::arguments(&server, &s.fingerprint())?;
    Ok(script(ip, &args, ipxe))
}

fn script(ip: Ipv4Addr, args: &str, ipxe: bool) -> String {
    let (kernel, initrd) = (rescue::KERNEL, rescue::INITRD);
    if ipxe {
        let base = format!("http://{ip}:{HTTP}/pxe");
        return format!("#!ipxe\nkernel {base}/{kernel} initrd={initrd} quiet {args}\ninitrd {base}/{initrd}\nboot\n");
    }
    let base = format!("(http,{ip}:{HTTP})/pxe");
    format!(
        "set timeout=0
menuentry \"Bastion Rettungssystem\" {{
  echo \"Bastion Rettungssystem wird geladen ...\"
  linux {base}/{kernel} quiet {args}
  initrd {base}/{initrd}
}}
"
    )
}

// ---------- Proxy-DHCP ----------

fn proxy_dhcp(end: &AtomicBool, u: &UdpSocket, ip: Ipv4Addr, port: u16) -> Result<()> {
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
    while let Some((req, from)) = receive(end, u, &mut buf)? {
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
        _ if get(77) == b"iPXE" => format!("http://{ip}:{HTTP}/pxe/{IPXE}"),
        [0, 7 | 9] => UEFI.into(),
        [] | [0, 0] => BIOS.into(),
        // ARM und 32 Bit: dafür gibt es kein Rettungssystem
        _ => return None,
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

/// Gibt die Starter und ihr Menü heraus, sonst nichts. Jede Übertragung hat ihren eigenen Port.
fn tftp(s: &App, end: &AtomicBool, u: &UdpSocket) -> Result<()> {
    const AT_ONCE: usize = 64;
    let active = Arc::new(AtomicUsize::new(0));
    let mut buf = [0; 1500];
    while let Some((req, from)) = receive(end, u, &mut buf)? {
        let [0, 1, rest @ ..] = req else { continue };
        let words: Vec<String> = rest.split(|b| *b == 0).map(|w| String::from_utf8_lossy(w).into_owned()).collect();
        let name = words[0].rsplit(['/', '\\']).next().unwrap_or("").to_owned();
        if !(name == GRUB || LOADERS.contains(&&*name)) || active.load(SeqCst) >= AT_ONCE {
            let _ = u.send_to(&error(1, "File not found"), from);
            continue;
        }
        let (s, active) = (s.clone(), active.clone());
        active.fetch_add(1, SeqCst);
        thread::spawn(move || {
            let send = || {
                if name == GRUB {
                    let text = config(&s, address(&s)?, false)?;
                    return transfer(text.as_bytes(), text.len() as u64, &words[1..], from);
                }
                let f = File::open(loader(&name)?)?;
                let size = f.metadata()?.len();
                transfer(f, size, &words[1..], from)
            };
            if let Err(e) = send() {
                log!("TFTP {name} an {}: {e:#}", from.ip());
            }
            active.fetch_sub(1, SeqCst);
        });
    }
    Ok(())
}

fn transfer(mut f: impl Read, whole: u64, words: &[String], to: SocketAddr) -> Result<()> {
    let u = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    u.connect(to)?;
    // Schickt so lange, bis der Rechner dieses Stück bestätigt. `false`: Er
    // will nicht mehr. UEFI fragt so zuerst nur nach der Größe.
    let send = |packet: &[u8], block: u16| -> Result<bool> {
        let mut buf = [0; 600];
        for _ in 0..6 {
            u.send(packet)?;
            let end = std::time::Instant::now() + Duration::from_secs(2);
            while let Some(left) = end.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero()) {
                u.set_read_timeout(Some(left))?;
                match u.recv(&mut buf) {
                    Ok(n) if n >= 4 && buf[..4] == [0, 4, (block >> 8) as u8, block as u8] => return Ok(true),
                    Ok(n) if n >= 2 && buf[..2] == [0, 5] => return Ok(false),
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
            ("tsize", Ok(_)) => whole,
            _ => continue,
        };
        accepted.extend(format!("{key}\0{value}\0").bytes());
    }
    if !accepted.is_empty() && !send(&[&[0, 6][..], &accepted].concat(), 0)? {
        return Ok(());
    }
    let mut block = 1u16;
    loop {
        let mut data = vec![0, 3, (block >> 8) as u8, block as u8];
        let n = f.by_ref().take(size as u64).read_to_end(&mut data)?;
        if !send(&data, block)? || n < size {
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
        assert_eq!((boot(&r), &r[4..8], &r[20..24]), (UEFI.into(), &b"abcd"[..], &[192, 0, 2, 1][..]));
        assert_eq!(options(&r[240..])[&53], [2]);
        assert_eq!(boot(&reply(&request(1, &[93, 2, 0, 0]), IP, 67).unwrap()), BIOS);
        assert!(reply(&request(1, &[93, 2, 0, 11]), IP, 67).is_none(), "ARM");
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
    fn starts_without_asking() {
        let grub = script(IP, "bastion.server=https://192.0.2.1:8443 bastion.fp=ab", false);
        assert!(
            grub.starts_with("set timeout=0\n") && grub.contains("linux (http,192.0.2.1:8080)/pxe/linux-vmlinuz quiet bastion.server=")
        );
        let ipxe = script(IP, "bastion.fp=ab", true);
        assert!(ipxe.starts_with("#!ipxe\nkernel http://192.0.2.1:8080/pxe/linux-vmlinuz ") && ipxe.ends_with("\nboot\n"));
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
        let server = thread::spawn(move || transfer(f, 3000, &words, to).unwrap());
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
