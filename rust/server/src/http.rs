//! Verbindet die Adressen mit den Funktionen dahinter.
//!
//! Die meisten Funktionen warten auf Datenbank oder Platte und laufen deshalb
//! in eigenen Threads. Zuerst wird die Anmeldung geprüft, erst danach der
//! Inhalt gelesen: Ohne Anmeldung kann niemand Speicher belegen.

use crate::auth::{Principal, Right, User};
use crate::state::{Server, lock};
use anyhow::Result as Any;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{ConnectInfo, Extension, FromRequestParts, RawPathParams, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter, on};
use flate2::{Compression, write::GzEncoder};
use http_body_util::BodyExt;
use serde::{Serialize, de::DeserializeOwned};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

pub type App = Arc<Server>;
pub type Reply = Result<Response, Fail>;

/// Größe jeder Anfrage außer hochgeladenen Blöcken.
const MAX_JSON: usize = 4 << 20;
pub const MAX_CHUNK: usize = 16 << 20;

/// Fehler mit Statuscode. Den Text liest der Mensch vor dem Bildschirm.
#[derive(Debug)]
pub struct Fail(pub StatusCode, pub String);

pub fn fail<T>(code: u16, text: impl Into<String>) -> Result<T, Fail> {
    Err(Fail(StatusCode::from_u16(code).expect("gültiger Code"), text.into()))
}

impl<E: Into<anyhow::Error>> From<E> for Fail {
    fn from(e: E) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{:#}", e.into()))
    }
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        if self.0.is_server_error() {
            log!("Fehler {}: {}", self.0.as_u16(), self.1);
        }
        (self.0, [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")], self.1 + "\n").into_response()
    }
}

/// Gibt einem Fehler einen anderen Statuscode als 500.
pub trait Code<T> {
    fn code(self, code: u16) -> Result<T, Fail>;
}

impl<T, E: Into<anyhow::Error>> Code<T> for Result<T, E> {
    fn code(self, code: u16) -> Result<T, Fail> {
        self.or_else(|e| fail(code, format!("{:#}", e.into())))
    }
}

pub fn json(v: &impl Serialize) -> Reply {
    let head = [(header::CONTENT_TYPE, "application/json; charset=utf-8"), (header::CACHE_CONTROL, "no-store")];
    Ok((head, serde_json::to_vec(v)?).into_response())
}

pub fn ok() -> Reply {
    json(&serde_json::json!({"ok": "1"}))
}

pub fn empty() -> Reply {
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Kam die Anfrage verschlüsselt an?
#[derive(Clone, Copy)]
pub struct Tls(pub bool);

pub struct Req {
    pub method: Method,
    pub path: String,
    pub headers: HeaderMap,
    pub body: Bytes,
    params: Vec<(String, String)>,
    query: Vec<(String, String)>,
    peer: SocketAddr,
    pub tls: bool,
    /// Unter welchem Namen und Port der Server angesprochen wurde.
    pub host: String,
}

/// Löst `%41` und `+` in einer Adresse auf.
pub fn unescape(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 2;
            }
            (b'+', ..) => out.push(b' '),
            (c, ..) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Req {
    /// Teil der Adresse, zum Beispiel `{id}`.
    pub fn param(&self, name: &str) -> &str {
        self.params.iter().find(|p| p.0 == name).map_or("", |p| &p.1)
    }

    pub fn id(&self) -> i64 {
        self.param("id").parse().unwrap_or(0)
    }

    pub fn query(&self, name: &str) -> &str {
        self.query.iter().find(|p| p.0 == name).map_or("", |p| &p.1)
    }

    pub fn has_query(&self, name: &str) -> bool {
        self.query.iter().any(|p| p.0 == name)
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        let all = self.headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok());
        all.flat_map(|v| v.split(';')).filter_map(|c| c.trim().split_once('=')).find(|c| c.0 == name).map(|c| c.1)
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Fail> {
        serde_json::from_slice(&self.body).or_else(|e| fail(400, format!("ungültige Anfrage: {e}")))
    }

    /// Wie `json`. Felder mit `null` gelten als nicht angegeben.
    pub fn fields<T: DeserializeOwned>(&self) -> Result<T, Fail> {
        let mut v: serde_json::Value = self.json()?;
        if let Some(o) = v.as_object_mut() {
            o.retain(|_, v| !v.is_null());
        }
        serde_json::from_value(v).or_else(|e| fail(400, format!("ungültige Anfrage: {e}")))
    }

    /// Adresse des Clients. Hinter einem Reverse-Proxy auf diesem Rechner die,
    /// die der Proxy angehängt hat. Von anderswo zählt der Kopf nicht.
    pub fn client_ip(&self) -> String {
        let ip = self.peer.ip().to_canonical();
        if !self.tls && ip.is_loopback() {
            let last = self.headers.get_all("x-forwarded-for").iter().next_back().and_then(|v| v.to_str().ok());
            if let Some(Ok(fwd)) = last.and_then(|v| v.rsplit(',').next()).map(|v| v.trim().parse::<IpAddr>()) {
                return fwd.to_string();
            }
        }
        ip.to_string()
    }
}

/// Zerlegt eine Anfrage. Der Inhalt fehlt noch.
pub async fn split(s: &App, req: Request) -> Result<(Req, Body), Fail> {
    let (mut parts, body) = req.into_parts();
    let params = RawPathParams::from_request_parts(&mut parts, s).await.or_else(|_| fail(400, "ungültige Adresse"))?;
    let params = params.iter().map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    let query = fields(parts.uri.query().unwrap_or(""));
    let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map_or(([0, 0, 0, 0], 0).into(), |c| c.0);
    let tls = parts.extensions.get::<Tls>().is_some_and(|t| t.0);
    let path = parts.uri.path().to_owned();
    let host = parts.headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let host = parts.uri.authority().map(|a| a.as_str()).or(host).unwrap_or("").to_owned();
    Ok((Req { method: parts.method, path, headers: parts.headers, body: Bytes::new(), params, query, peer, tls, host }, body))
}

pub async fn read_body(req: &mut Req, body: Body, limit: usize) -> Result<(), Fail> {
    let len = req.header("content-length").parse().unwrap_or(0);
    if len > limit {
        return fail(413, "Anfrage zu groß");
    }
    req.body = to_bytes(body, limit).await.or_else(|_| fail(400, "Anfrage unvollständig oder zu groß"))?;
    Ok(())
}

/// Führt etwas aus, das auf Datenbank oder Platte wartet.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, Fail> + Send + 'static) -> Result<T, Fail> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|_| fail(500, "interner Fehler"))
}

fn endpoint<C: Send + Sync + 'static>(
    m: MethodFilter,
    limit: usize,
    auth: impl Fn(&Server, &Req) -> Result<C, Fail> + Clone + Send + Sync + 'static,
    f: fn(&App, &Req, &C) -> Reply,
) -> MethodRouter<App> {
    on(m, move |State(s): State<App>, req: Request| async move {
        let (mut req, body) = split(&s, req).await?;
        let s1 = s.clone();
        let (caller, mut req) = blocking(move || Ok((auth(&s1, &req)?, std::mem::take(&mut req)))).await?;
        read_body(&mut req, body, limit).await?;
        blocking(move || f(&s, &req, &caller)).await
    })
}

fn fields(query: &str) -> Vec<(String, String)> {
    let pairs = query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, "")));
    pairs.map(|(k, v)| (unescape(k), unescape(v))).collect()
}

#[cfg(test)]
impl Req {
    pub fn asking(query: &str) -> Self {
        Self { query: fields(query), ..Self::default() }
    }
}

impl Default for Req {
    fn default() -> Self {
        Self {
            method: Method::GET,
            path: String::new(),
            headers: HeaderMap::new(),
            body: Bytes::new(),
            params: vec![],
            query: vec![],
            peer: ([0, 0, 0, 0], 0).into(),
            tls: false,
            host: String::new(),
        }
    }
}

/// Ohne Anmeldung.
pub fn public(m: MethodFilter, f: fn(&App, &Req, &()) -> Reply) -> MethodRouter<App> {
    endpoint(m, MAX_JSON, |_, _| Ok(()), f)
}

/// Angemeldete Person mit diesem Recht.
pub fn admin(m: MethodFilter, right: Right, f: fn(&App, &Req, &User) -> Reply) -> MethodRouter<App> {
    endpoint(m, MAX_JSON, move |s, r| s.admin(r, right), f)
}

pub fn agent(m: MethodFilter, f: fn(&App, &Req, &Principal) -> Reply) -> MethodRouter<App> {
    endpoint(m, MAX_JSON, Server::agent_only, f)
}

/// Agent, der einen Datenblock schickt.
pub fn agent_chunk(m: MethodFilter, f: fn(&App, &Req, &Principal) -> Reply) -> MethodRouter<App> {
    endpoint(m, MAX_CHUNK, Server::agent_only, f)
}

/// Agent oder Rettungssystem.
pub fn agent_or_restore(m: MethodFilter, f: fn(&App, &Req, &Principal) -> Reply) -> MethodRouter<App> {
    endpoint(m, MAX_JSON, Server::agent_auth, f)
}

// ---------- Große Antworten und Anfragen ----------

/// Antwort in Teilen. Ein Fehler trennt die Verbindung, damit niemand das
/// bisher Übertragene für vollständig hält.
pub struct Parts(pub mpsc::Receiver<io::Result<Bytes>>);

impl axum::body::HttpBody for Parts {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<io::Result<http_body::Frame<Bytes>>>> {
        self.0.poll_recv(cx).map(|p| p.map(|p| p.map(http_body::Frame::data)))
    }
}

struct Pipe {
    tx: mpsc::Sender<io::Result<Bytes>>,
    buf: Vec<u8>,
}

impl Write for Pipe {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(b);
        if self.buf.len() >= 64 << 10 {
            self.flush()?;
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let part = std::mem::take(&mut self.buf).into();
        self.tx.blocking_send(Ok(part)).map_err(|_| io::Error::new(ErrorKind::BrokenPipe, "Empfänger hat die Verbindung getrennt"))
    }
}

/// Antwort, deren Inhalt erst beim Senden entsteht.
fn stream(size: Option<u64>, what: String, f: impl FnOnce(&mut dyn Write) -> Any<()> + Send + 'static) -> Response {
    let (tx, rx) = mpsc::channel(8);
    tokio::task::spawn_blocking(move || {
        let mut out = Pipe { tx, buf: vec![] };
        if let Err(e) = f(&mut out).and_then(|()| Ok(out.flush()?)) {
            log!("{what} abgebrochen: {e:#}");
            let _ = out.tx.blocking_send(Err(io::Error::other("abgebrochen")));
        }
    });
    let mut r = Response::new(Body::new(Parts(rx)));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Some(n) = size {
        r.headers_mut().insert(header::CONTENT_LENGTH, n.into());
    }
    r
}

/// Wie `stream`, als Datei zum Herunterladen.
pub fn download(name: &str, size: Option<u64>, what: String, f: impl FnOnce(&mut dyn Write) -> Any<()> + Send + 'static) -> Reply {
    let mut r = stream(size, what, f);
    attachment(&mut r, name)?;
    Ok(r)
}

/// Antwort mit bekannter Größe, auf Wunsch erst ab einer Stelle: So geht ein
/// abgebrochener Download weiter. `f` schreibt den Inhalt ab dieser Stelle.
/// Browser setzen nur fort, wenn `tag` derselbe ist wie beim ersten Mal.
pub fn ranged(r: &Req, size: u64, tag: &str, what: String, f: impl FnOnce(u64, &mut dyn Write) -> Any<()> + Send + 'static) -> Reply {
    let from = r.header("range").strip_prefix("bytes=").and_then(|v| v.split_once('-'));
    // Nur bis zum Ende, ein Stück aus der Mitte braucht niemand
    let from = from.filter(|(_, end)| end.is_empty() || end.parse() == Ok(size.saturating_sub(1))).and_then(|(from, _)| from.parse().ok());
    let same = r.header("if-range").is_empty() || (!tag.is_empty() && r.header("if-range") == tag);
    let from: Option<u64> = from.filter(|f| *f < size && same);
    let start = from.unwrap_or(0);
    let mut a = stream(Some(size - start), what, move |w| f(start, w));
    let h = a.headers_mut();
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if !tag.is_empty() {
        h.insert(header::ETAG, tag.parse()?);
    }
    if from.is_some() {
        h.insert(header::CONTENT_RANGE, format!("bytes {start}-{}/{size}", size - 1).parse()?);
        *a.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    Ok(a)
}

/// Schickt eine Datei des Servers, auf Wunsch erst ab einer Stelle: So geht
/// ein abgebrochener Download weiter.
pub fn file(r: &Req, path: &Path, name: Option<&str>) -> Reply {
    piece(r, path, None, (0, vec![]), name)
}

/// Wie `file`, aber nur das Stück mit diesem Anfang und dieser Länge, und ab
/// einer Stelle darin mit anderem Inhalt.
pub fn piece(r: &Req, path: &Path, part: Option<(u64, u64)>, (at, patch): (u64, Vec<u8>), name: Option<&str>) -> Reply {
    let Some(mut f) = File::open(path).ok().filter(|f| f.metadata().is_ok_and(|m| m.is_file())) else {
        return fail(404, "404 page not found");
    };
    let (base, size) = part.unwrap_or((0, f.metadata()?.len()));
    let mut a = ranged(r, size, "", path.display().to_string(), move |start, w| {
        let end = at + patch.len() as u64;
        let mut copy = |from: u64, to: u64, w: &mut dyn Write| -> io::Result<()> {
            f.seek(SeekFrom::Start(base + from))?;
            io::copy(&mut Read::by_ref(&mut f).take(to.saturating_sub(from)), w)?;
            Ok(())
        };
        copy(start, at, w)?;
        w.write_all(&patch[(start.clamp(at, end) - at) as usize..])?;
        copy(start.max(end), size, w)?;
        Ok(())
    })?;
    if let Some(n) = name {
        attachment(&mut a, n)?;
    }
    Ok(a)
}

/// Kennzeichnet eine Antwort als Datei mit diesem Namen.
pub fn attachment(r: &mut Response, name: &str) -> Any<()> {
    let safe = |c: u8| c.is_ascii_alphanumeric() || b"-._~".contains(&c);
    let name: String = name.bytes().map(|c| if safe(c) { char::from(c).to_string() } else { format!("%{c:02X}") }).collect();
    let h = r.headers_mut();
    h.entry(header::CONTENT_TYPE).or_insert(HeaderValue::from_static("application/octet-stream"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_DISPOSITION, format!("attachment; filename*=UTF-8''{name}").parse()?);
    Ok(())
}

/// Inhalt einer Anfrage, der beim Lesen erst ankommt.
pub struct Upload {
    rx: mpsc::Receiver<io::Result<Bytes>>,
    cur: Bytes,
}

impl Read for Upload {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        while self.cur.is_empty() {
            match self.rx.blocking_recv() {
                Some(p) => self.cur = p?,
                None => return Ok(0),
            }
        }
        let n = b.len().min(self.cur.len());
        b[..n].copy_from_slice(&self.cur.split_to(n));
        Ok(n)
    }
}

/// So lange darf eine Übertragung stillstehen.
const STALLED: Duration = Duration::from_secs(120);

/// Wie `admin`, für Dateien, die nicht in den Speicher passen.
pub fn upload(m: MethodFilter, right: Right, f: fn(&App, &Req, &User, Upload) -> Reply) -> MethodRouter<App> {
    on(m, move |State(s): State<App>, req: Request| async move {
        let (mut req, mut body) = split(&s, req).await?;
        let s1 = s.clone();
        let (user, req) = blocking(move || Ok((s1.admin(&req, right)?, std::mem::take(&mut req)))).await?;
        let (tx, rx) = mpsc::channel(16);
        let mut pump = tokio::spawn(async move {
            let mut wanted = true;
            loop {
                let part = match tokio::time::timeout(STALLED, body.frame()).await {
                    Ok(None) => return,
                    Ok(Some(Ok(f))) => match f.into_data() {
                        Ok(d) => Ok(d),
                        Err(_) => continue,
                    },
                    Ok(Some(Err(e))) => Err(io::Error::new(ErrorKind::ConnectionAborted, format!("Übertragung abgebrochen: {e}"))),
                    Err(_) => Err(io::Error::new(ErrorKind::TimedOut, "Übertragung steht seit 2 Minuten still")),
                };
                let last = part.is_err();
                wanted = wanted && tx.send(part).await.is_ok();
                if last {
                    return;
                }
            }
        });
        let r = blocking(move || f(&s, &req, &user, Upload { rx, cur: Bytes::new() })).await;
        // Wer noch sendet, liest die Antwort nicht. Nach einer Ablehnung nimmt
        // der Server den Rest deshalb noch kurz an und verwirft ihn.
        if tokio::time::timeout(Duration::from_secs(10), &mut pump).await.is_err() {
            pump.abort();
        }
        r
    })
}

// ---------- Weboberfläche ----------

#[derive(rust_embed::RustEmbed)]
#[folder = "../../internal/server/web"]
struct Web;

#[derive(rust_embed::RustEmbed)]
#[folder = "../../internal/server/webext"]
struct Ext;

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

/// Gepackte Dateien der Oberfläche. Sie ändern sich nicht, solange der Server
/// läuft, einmal packen genügt.
static PACKED: LazyLock<Mutex<HashMap<String, Bytes>>> = LazyLock::new(Mutex::default);

fn packed(name: &str, data: &[u8]) -> std::io::Result<Bytes> {
    let mut all = lock(&PACKED);
    if let Some(b) = all.get(name) {
        return Ok(b.clone());
    }
    let mut z = GzEncoder::new(vec![], Compression::best());
    z.write_all(data)?;
    let b = Bytes::from(z.finish()?);
    all.insert(name.to_owned(), b.clone());
    Ok(b)
}

/// Nimmt der Browser gzip an? `gzip;q=0` heißt nein.
fn takes_gzip(h: &HeaderMap) -> bool {
    h.get_all(header::ACCEPT_ENCODING).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).any(|v| {
        let (name, q) = v.split_once(';').unwrap_or((v, ""));
        let q = q.trim().strip_prefix("q=").map_or(Ok(1.0), str::parse::<f32>);
        name.trim().eq_ignore_ascii_case("gzip") && q.is_ok_and(|q| q > 0.0)
    })
}

pub async fn web(Extension(Tls(_)): Extension<Tls>, req: Request) -> Response {
    let path = req.uri().path().trim_start_matches('/');
    if path.starts_with("api/") {
        return Fail(StatusCode::NOT_IMPLEMENTED, "Diese Adresse gibt es nicht".into()).into_response();
    }
    let get = |path: &str| match path.strip_prefix("ext/") {
        Some(p) => Ext::get(p),
        None => Web::get(path),
    };
    let name = if path.is_empty() { "index.html" } else { path };
    let Some(file) = (if req.method() == Method::GET || req.method() == Method::HEAD { get(name) } else { None }) else {
        return (StatusCode::NOT_FOUND, "404 page not found\n").into_response();
    };
    let mut data = file.data.into_owned();
    if name == "index.html" {
        let tags = r#"<link rel="stylesheet" href="/ext/ext.css"><script type="module" src="/ext/main.js"></script></head>"#;
        data = String::from_utf8_lossy(&data).replacen("</head>", tags, 1).into_bytes();
    }
    // Schriften und Bilder sind schon gepackt
    let kind = content_type(name);
    let text = ["text/", "image/svg", "application/json"].iter().any(|t| kind.starts_with(t));
    let small = if text && takes_gzip(req.headers()) { packed(name, &data).ok() } else { None };
    let gzip = small.is_some();
    let mut r = ([(header::CONTENT_TYPE, kind)], small.unwrap_or_else(|| data.into())).into_response();
    let h = r.headers_mut();
    if text {
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if gzip {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    let csp = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:";
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp));
    if name == "index.html" || name.starts_with("ext/") {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    } else if name.starts_with("assets/") {
        // Der Name enthält eine Prüfsumme des Inhalts, eine neue Fassung heißt anders
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(tls: bool, peer: &str, fwd: Option<&'static str>) -> Req {
        let mut r = Req { tls, peer: peer.parse().unwrap(), ..Req::default() };
        if let Some(f) = fwd {
            r.headers.append("x-forwarded-for", HeaderValue::from_static(f));
        }
        r
    }

    #[test]
    fn forwarded_only_from_local_proxy() {
        assert_eq!(req(false, "127.0.0.1:1", Some("198.51.100.1, 192.0.2.7")).client_ip(), "192.0.2.7");
        assert_eq!(req(true, "127.0.0.1:1", Some("192.0.2.7")).client_ip(), "127.0.0.1");
        assert_eq!(req(false, "192.0.2.9:1", Some("192.0.2.7")).client_ip(), "192.0.2.9");
        assert_eq!(req(false, "[::1]:1", Some("Unsinn")).client_ip(), "::1");
    }

    #[tokio::test]
    async fn packs_and_caches_the_interface() {
        let get = async |path: &str, accept: &'static str| {
            let req = axum::http::Request::get(path).header(header::ACCEPT_ENCODING, accept).body(axum::body::Body::empty()).unwrap();
            let (parts, body) = web(Extension(Tls(true)), req).await.into_parts();
            (parts.headers, axum::body::to_bytes(body, usize::MAX).await.unwrap())
        };
        let script = Web::iter().find(|n| n.starts_with("assets/") && n.ends_with(".js")).unwrap();
        for _ in 0..2 {
            let (h, body) = get(&format!("/{script}"), "br, gzip;q=0.5").await;
            assert_eq!(h[header::CONTENT_ENCODING], "gzip");
            assert_eq!(h[header::VARY], "Accept-Encoding");
            assert_eq!(h[header::CACHE_CONTROL], "public, max-age=31536000, immutable");
            let mut plain = vec![];
            std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&body[..]), &mut plain).unwrap();
            assert_eq!(plain, Web::get(&script).unwrap().data);
            assert!(body.len() * 2 < plain.len());
        }
        for none in ["", "br", "gzip;q=0", "gzip; q=0.0"] {
            let (h, body) = get(&format!("/{script}"), none).await;
            assert!(!h.contains_key(header::CONTENT_ENCODING), "{none}");
            assert_eq!(body[..], *Web::get(&script).unwrap().data);
        }
        let (h, body) = get("/", "gzip").await;
        assert_eq!((&h[header::CACHE_CONTROL], &h[header::CONTENT_ENCODING]), (&"no-cache".parse().unwrap(), &"gzip".parse().unwrap()));
        let mut page = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&body[..]), &mut page).unwrap();
        assert!(page.contains("/ext/main.js"));
    }

    #[test]
    fn unescapes_addresses() {
        assert_eq!(unescape("/srv/%C3%BC+b%2Fc%zz%4"), "/srv/ü b/c%zz%4");
    }
}
