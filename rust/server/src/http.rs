//! Verbindet die Adressen mit den Funktionen dahinter.
//!
//! Die meisten Funktionen warten auf Datenbank oder Platte und laufen deshalb
//! in eigenen Threads. Zuerst wird die Anmeldung geprüft, erst danach der
//! Inhalt gelesen: Ohne Anmeldung kann niemand Speicher belegen.

use crate::auth::{Principal, Right, User};
use crate::state::Server;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{ConnectInfo, Extension, FromRequestParts, RawPathParams, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter, on};
use serde::{Serialize, de::DeserializeOwned};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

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
            eprintln!("Fehler {}: {}", self.0.as_u16(), self.1);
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
    tls: bool,
}

/// Löst `%41` und `+` in einer Adresse auf.
fn unescape(s: &str) -> String {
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
    let query = parts.uri.query().unwrap_or("").split('&').filter(|p| !p.is_empty());
    let query = query.map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (unescape(k), unescape(v))).collect();
    let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map_or(([0, 0, 0, 0], 0).into(), |c| c.0);
    let tls = parts.extensions.get::<Tls>().is_some_and(|t| t.0);
    let path = parts.uri.path().to_owned();
    Ok((Req { method: parts.method, path, headers: parts.headers, body: Bytes::new(), params, query, peer, tls }, body))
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

pub async fn web(Extension(Tls(_)): Extension<Tls>, req: Request) -> Response {
    let path = req.uri().path().trim_start_matches('/');
    if path.starts_with("api/") {
        return Fail(StatusCode::NOT_IMPLEMENTED, "Diese Funktion gibt es in der Rust-Version noch nicht".into()).into_response();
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
    let mut r = ([(header::CONTENT_TYPE, content_type(name))], data).into_response();
    let h = r.headers_mut();
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    let csp = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:";
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp));
    if name == "index.html" || name.starts_with("ext/") {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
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

    #[test]
    fn unescapes_addresses() {
        assert_eq!(unescape("/srv/%C3%BC+b%2Fc%zz%4"), "/srv/ü b/c%zz%4");
    }
}
