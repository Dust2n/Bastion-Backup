//! Die wenigen Aufrufe der vSphere-Schnittstelle, die eine Sicherung braucht.

use crate::client::{pinned, readable};
use crate::upload::{Cancel, lock};
use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::Method;
use reqwest::blocking::{Body, Client, Response};
use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

/// Verweis auf ein Objekt des Hosts, etwa eine VM.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct Obj {
    pub kind: String,
    pub id: String,
}

impl Obj {
    pub fn new(kind: &str, id: &str) -> Self {
        Self { kind: kind.into(), id: id.into() }
    }

    pub fn xml(&self, tag: &str) -> String {
        format!("<{tag} type=\"{}\">{}</{tag}>", esc(&self.kind), esc(&self.id))
    }
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Ein Element der Antwort.
#[derive(Debug, Default, Clone)]
pub struct Node {
    tag: String,
    /// Klasse des Objekts, etwa `VirtualVmxnet3`.
    pub class: String,
    pub text: String,
    kids: Vec<Self>,
}

impl Node {
    fn from(n: roxmltree::Node) -> Self {
        // Ein Verweis nennt beides: xsi:type="ManagedObjectReference" type="Task"
        let plain = n.attributes().find(|a| a.name() == "type" && a.namespace().is_none()).map(|a| a.value());
        let class = plain.or_else(|| n.attribute((XSI, "type"))).unwrap_or_default();
        Self {
            tag: n.tag_name().name().into(),
            class: class.rsplit(':').next().unwrap_or_default().into(),
            text: n.text().unwrap_or_default().into(),
            kids: n.children().filter(roxmltree::Node::is_element).map(Self::from).collect(),
        }
    }

    pub fn parse(xml: &str) -> Result<Self> {
        Ok(Self::from(roxmltree::Document::parse(xml).context("Antwort des VMware-Hosts nicht lesbar")?.root_element()))
    }

    pub fn all<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a Self> {
        self.kids.iter().filter(move |k| k.tag == tag)
    }

    /// Findet `config.hardware`.
    pub fn get(&self, path: &str) -> Option<&Self> {
        path.split('.').try_fold(self, |n, tag| n.kids.iter().find(|k| k.tag == tag))
    }

    pub fn text(&self, path: &str) -> &str {
        self.get(path).map_or("", |n| &n.text)
    }

    pub fn num(&self, path: &str) -> i64 {
        self.text(path).parse().unwrap_or(0)
    }

    pub fn obj(&self) -> Obj {
        Obj::new(&self.class, &self.text)
    }

    /// Enthält diese Liste von Verweisen das Objekt?
    pub fn refers(&self, o: &Obj) -> bool {
        self.kids.iter().any(|k| k.text == o.id)
    }
}

/// Der Host hat den Aufruf abgelehnt.
#[derive(Debug)]
pub struct Fault {
    pub kind: String,
    pub text: String,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(if self.text.is_empty() { &self.kind } else { &self.text })
    }
}

impl std::error::Error for Fault {}

pub fn fault(e: &anyhow::Error) -> Option<&str> {
    e.downcast_ref::<Fault>().map(|f| &*f.kind)
}

/// Adresse eines ESXi-Hosts oder vCenters mit Konto.
#[derive(serde::Serialize, serde::Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Conn {
    pub host: String,
    pub user: String,
    pub password: String,
    /// SHA-256 des Zertifikats. Leer: noch nicht bestätigt.
    pub thumbprint: String,
}

impl Conn {
    pub fn address(&self) -> &str {
        authority(self.host.trim())
    }
}

/// Das Zertifikat ist gelesen, aber noch von niemandem bestätigt.
#[derive(Debug)]
pub struct Unconfirmed;

impl fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Zertifikat des Hosts noch nicht bestätigt")
    }
}

impl std::error::Error for Unconfirmed {}

pub struct Session {
    conn: Conn,
    http: Client,
    cookie: Mutex<String>,
    /// ESXi-Hosts, die Platten selbst ausliefern, jeder mit eigenem Zertifikat
    peers: Mutex<HashMap<String, Client>>,
    /// Version der Schnittstelle. Ohne sie antwortet der Host wie vor 20 Jahren.
    version: String,
    pub about: String,
    /// Ein vCenter statt eines einzelnen Hosts.
    pub center: bool,
    pub root: Obj,
    pub collector: Obj,
    pub views: Obj,
    pub disks: Obj,
    pub files: Obj,
    login: Obj,
}

/// Rechner und Port einer Adresse.
fn authority(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, h)| h).split('/').next().unwrap_or_default()
}

pub fn clean_print(s: &str) -> String {
    s.to_lowercase().replace([':', ' ', '-'], "")
}

impl Session {
    /// Meldet sich an. Das Passwort geht nur an einen Host mit bekanntem
    /// Zertifikat. `seen` ist danach das gezeigte Zertifikat.
    pub fn login(conn: &Conn, seen: &Arc<Mutex<String>>) -> Result<Self> {
        ensure!(!conn.address().is_empty(), "kein VMware-Host angegeben");
        let want = clean_print(&conn.thumbprint);
        let mut s = Self {
            conn: conn.clone(),
            http: pinned(&want, seen.clone())?,
            cookie: Mutex::default(),
            peers: Mutex::default(),
            version: String::new(),
            about: String::new(),
            center: false,
            root: Obj::default(),
            collector: Obj::default(),
            views: Obj::default(),
            disks: Obj::default(),
            files: Obj::default(),
            login: Obj::default(),
        };
        let r = s.call(&Obj::new("ServiceInstance", "ServiceInstance"), "RetrieveServiceContent", "");
        let shown = lock(seen).clone();
        if !shown.is_empty() && shown != want {
            if want.is_empty() {
                return Err(Unconfirmed.into());
            }
            bail!("das Zertifikat des Hosts hat sich geändert (SHA-256 {shown}, erwartet {want}): Host in Bastion neu bestätigen");
        }
        let c = r.with_context(|| format!("{} nicht erreichbar", conn.host))?;
        let c = c.get("returnval").context("Antwort des VMware-Hosts unvollständig")?;
        let obj = |tag| c.get(tag).map(Node::obj).unwrap_or_default();
        s.about = c.text("about.fullName").into();
        s.center = c.text("about.apiType") == "VirtualCenter";
        s.version = c.text("about.apiVersion").into();
        s.root = obj("rootFolder");
        s.collector = obj("propertyCollector");
        s.views = obj("viewManager");
        s.disks = obj("virtualDiskManager");
        s.files = obj("fileManager");
        s.login = obj("sessionManager");
        s.sign_in()?;
        Ok(s)
    }

    fn sign_in(&self) -> Result<()> {
        let c = &self.conn;
        let args = format!("<userName>{}</userName><password>{}</password>", esc(&c.user), esc(&c.password));
        let r = self.once(&self.login, "Login", &args);
        r.map(drop).map_err(|e| match fault(&e) {
            Some(_) => anyhow!("Anmeldung an {} als {} fehlgeschlagen (Benutzer/Passwort prüfen)", c.host, c.user),
            None => e.context(format!("Anmeldung an {}", c.host)),
        })
    }

    pub fn call(&self, this: &Obj, method: &str, args: &str) -> Result<Node> {
        match self.once(this, method, args) {
            // Der Host beendet eine Sitzung nach 30 Minuten ohne Aufruf,
            // während noch eine große Platte läuft
            Err(e) if fault(&e) == Some("NotAuthenticated") => {
                self.sign_in()?;
                self.once(this, method, args)
            }
            r => r,
        }
    }

    fn once(&self, this: &Obj, method: &str, args: &str) -> Result<Node> {
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Envelope xmlns=\"http://schemas.xmlsoap.org/soap/envelope/\" xmlns:xsi=\"{XSI}\" \
             xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\"><Body><{method} xmlns=\"urn:vim25\">{}{args}</{method}></Body></Envelope>",
            this.xml("_this")
        );
        let action = if self.version.is_empty() { "urn:vim25".into() } else { format!("urn:vim25/{}", self.version) };
        let mut r = self
            .http
            .post(format!("https://{}/sdk", self.conn.address()))
            .timeout(Duration::from_secs(600))
            .header("Content-Type", "text/xml; charset=utf-8")
            .header("SOAPAction", action)
            .body(body);
        let cookie = lock(&self.cookie).clone();
        if !cookie.is_empty() {
            r = r.header("Cookie", cookie);
        }
        let r = r.send().map_err(readable)?;
        let set = r.headers().get_all("Set-Cookie").iter().filter_map(|c| c.to_str().ok()?.split(';').next());
        if let Some(c) = set.into_iter().find(|c| c.starts_with("vmware_soap_session")) {
            *lock(&self.cookie) = c.into();
        }
        let status = r.status();
        let text = r.text().map_err(readable)?;
        let Some(body) = Node::parse(&text).ok().and_then(|n| n.get("Body").cloned()) else {
            bail!("{} antwortet {status}", self.conn.host)
        };
        if let Some(f) = body.get("Fault") {
            let detail = f.get("detail").and_then(|d| d.kids.first()).map(|d| &d.class).filter(|c| !c.is_empty());
            let kind = detail.cloned().unwrap_or_default();
            return Err(Fault { kind, text: f.text("faultstring").trim().lines().next().unwrap_or_default().into() }.into());
        }
        body.kids.into_iter().next().with_context(|| format!("leere Antwort auf {method}"))
    }

    pub fn logout(&self) {
        let _ = self.once(&self.login, "Logout", "");
    }

    fn retrieve(&self, kind: &str, props: &[&str], from: &str) -> Result<Vec<(Obj, HashMap<String, Node>)>> {
        let paths: String = props.iter().flat_map(|p| ["<pathSet>", p, "</pathSet>"]).collect();
        let args = format!("<specSet><propSet><type>{kind}</type>{paths}</propSet><objectSet>{from}</objectSet></specSet>");
        let r = self.call(&self.collector, "RetrieveProperties", &args)?;
        let object = |o: &Node| {
            let props = o.all("propSet").filter_map(|p| Some((p.text("name").to_owned(), p.get("val")?.clone())));
            Some((o.get("obj")?.obj(), props.collect()))
        };
        Ok(r.all("returnval").filter_map(object).collect())
    }

    /// Eigenschaften eines Objekts. Was der Host nicht nennt, fehlt.
    pub fn props(&self, o: &Obj, props: &[&str]) -> Result<HashMap<String, Node>> {
        let mut r = self.retrieve(&o.kind, props, &o.xml("obj"))?;
        Ok(r.pop().with_context(|| format!("{} {} nicht gefunden", o.kind, o.id))?.1)
    }

    /// Alle VMs des Hosts.
    pub fn vms(&self, props: &[&str]) -> Result<Vec<(Obj, HashMap<String, Node>)>> {
        self.list("VirtualMachine", props)
    }

    /// Alle Objekte einer Art.
    pub fn list(&self, kind: &str, props: &[&str]) -> Result<Vec<(Obj, HashMap<String, Node>)>> {
        let args = format!("{}<type>{kind}</type><recursive>true</recursive>", self.root.xml("container"));
        let view =
            self.call(&self.views, "CreateContainerView", &args)?.get("returnval").with_context(|| format!("keine Liste: {kind}"))?.obj();
        let from = format!(
            "{}<skip>true</skip><selectSet xsi:type=\"TraversalSpec\"><type>ContainerView</type><path>view</path><skip>false</skip></selectSet>",
            view.xml("obj")
        );
        let r = self.retrieve(kind, props, &from);
        let _ = self.call(&view, "DestroyView", "");
        r
    }

    /// Startet eine Aufgabe und wartet auf ihr Ergebnis.
    pub fn task(&self, this: &Obj, method: &str, args: &str, cancel: &Cancel, mut progress: impl FnMut(i64)) -> Result<Node> {
        let t = self.call(this, method, args)?.get("returnval").context("Host nennt keine Aufgabe")?.obj();
        let mut pause = Duration::from_millis(200);
        loop {
            let info = self.props(&t, &["info"])?.remove("info").context("Aufgabe ohne Angaben")?;
            match info.text("state") {
                "success" => return Ok(info.get("result").cloned().unwrap_or_default()),
                "error" => {
                    let kind = info.get("error.fault").map(|f| f.class.clone()).unwrap_or_default();
                    return Err(Fault { kind, text: info.text("error.localizedMessage").into() }.into());
                }
                _ => progress(info.num("progress")),
            }
            if let Err(e) = cancel.sleep(pause) {
                let _ = self.call(&t, "CancelTask", "");
                return Err(e);
            }
            pause = (pause * 2).min(Duration::from_secs(2));
        }
    }

    /// Merkt sich den Fingerabdruck, den das vCenter für einen ESXi-Host nennt.
    pub fn trust(&self, url: &str, print: &str) -> Result<()> {
        let (host, print) = (authority(url), clean_print(print));
        if self.center && host != self.conn.address() && !print.is_empty() {
            lock(&self.peers).insert(host.into(), pinned(&print, Arc::default())?);
        }
        Ok(())
    }

    /// Lädt eine Datei des Hosts ab `from`.
    pub fn download(&self, url: &str, from: u64) -> Result<Response> {
        let host = authority(url);
        let peer = lock(&self.peers).get(host).cloned();
        let Some(peer) = peer else { return self.fetch(&self.http, url, from, true) };
        // Die Adresse selbst berechtigt zum Lesen, die Sitzung des vCenters geht den Host nichts an
        self.fetch(&peer, url, from, false).with_context(|| format!("ESXi-Host {host} (liefert die Platten selbst aus)"))
    }

    fn fetch(&self, http: &Client, url: &str, from: u64, own: bool) -> Result<Response> {
        let mut r = http.get(url);
        if own {
            r = r.header("Cookie", lock(&self.cookie).clone());
        }
        if from > 0 {
            r = r.header("Range", format!("bytes={from}-"));
        }
        let r = r.send().map_err(readable)?;
        ensure!(r.status().is_success(), "Host antwortet {}", r.status());
        // Ohne Teilabruf käme die Datei von vorn
        ensure!(from == 0 || r.status().as_u16() == 206, "Host liefert keine Teile einer Datei");
        Ok(r)
    }

    /// Schickt eine Datei an den Host, ihre Länge muss nicht bekannt sein.
    pub fn upload(&self, method: Method, url: &str, kind: &str, body: impl Read + Send + 'static) -> Result<()> {
        let peer = lock(&self.peers).get(authority(url)).cloned();
        let mut r = peer.as_ref().unwrap_or(&self.http).request(method, url).header("Content-Type", kind);
        // Wie beim Laden geht die Sitzung des vCenters den Host nichts an
        if peer.is_none() {
            r = r.header("Cookie", lock(&self.cookie).clone());
        }
        // Der Host liest nur bis zum Ende der Platte, der Rest störte die
        // nächste Anfrage über dieselbe Verbindung
        let r = r.header("Connection", "close").body(Body::new(body)).send().map_err(readable)?;
        ensure!(r.status().is_success(), "Host antwortet {}", r.status());
        Ok(())
    }

    pub fn url(&self, path: &str) -> String {
        format!("https://{}{path}", self.conn.address())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_answers() {
        let n = Node::parse(
            r#"<a xmlns="urn:vim25" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><obj xsi:type="ManagedObjectReference" type="VirtualMachine">42</obj>
            <v xsi:type="xsd:int" xmlns:xsd="x">7</v><b><c>x &amp; y</c></b><b><c>2</c></b></a>"#,
        )
        .unwrap();
        assert_eq!(n.get("obj").unwrap().obj(), Obj::new("VirtualMachine", "42"));
        assert_eq!((n.num("v"), n.text("b.c"), n.text("b.fehlt"), n.all("b").count()), (7, "x & y", "", 2));
        assert_eq!(Obj::new("Folder", "a<b").xml("f"), "<f type=\"Folder\">a&lt;b</f>");
        let c = |h: &str| Conn { host: h.into(), ..Conn::default() }.address().to_owned();
        assert_eq!((c("https://esx.firma.example/sdk"), c(" 192.0.2.7:8443 ")), ("esx.firma.example".into(), "192.0.2.7:8443".into()));
        assert_eq!(clean_print("AB:cd 01"), "abcd01");
        assert_eq!(authority("https://esx01.lab.example/nfc/52-a/disk-0.vmdk"), "esx01.lab.example");
    }
}
