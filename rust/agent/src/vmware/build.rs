//! Legt eine VM an.
//!
//! Eine VM von VMware bekommt ihre eigene Hardware zurück. Jede andere
//! bekommt SATA und für Windows e1000e, damit startet ihr System ohne neue
//! Treiber. Den Cloud-Kerneln von Debian fehlt e1000e, VMXNET3 hat jedes Linux.
//! Die Platten einer gesicherten VM nimmt der Host beim Anlegen entgegen.

use super::lease::{self, Lease};
use super::medium;
use super::soap::{Node, Obj, Session, esc, fault};
use super::stream::{Import, Pipe};
use super::{VMware, datacenter, encode, is_nic, members, memory, networks, plain, split, storages, text};
use crate::report::Report;
use crate::say;
use crate::target::{self, DiskWriter, Info, Options, Storage, Target};
use crate::upload::Cancel;
use crate::vm::{Vm, VmDisk};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::human;
use reqwest::Method;
use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SATA: &str = "VirtualAHCIController";
/// Die letzten Plätze am ersten SATA-Controller gehören den CDs.
const CDS: [usize; 2] = [28, 29];
/// Bringt jeder ESXi mit. `MountToolsInstaller` nimmt dieselbe Datei, wirft sie
/// aber beim nächsten Neustart wieder aus.
const TOOLS: &str = "[] /usr/lib/vmware/isoimages/windows.iso";

/// Anschluss einer Platte.
#[derive(Clone, PartialEq, Debug)]
struct Place {
    class: String,
    bus: usize,
    unit: usize,
}

impl Place {
    fn sata(bus: usize, unit: usize) -> Self {
        Self { class: SATA.into(), bus, unit }
    }

    /// Nummer des Controllers, wie ESXi sie selbst vergibt.
    fn controller(&self) -> usize {
        let base = match &*self.class {
            "VirtualIDEController" => 200,
            SATA => 15000,
            "VirtualNVMEController" => 31000,
            _ => 1000,
        };
        base + self.bus
    }
}

/// Anschlüsse der Platten in der Reihenfolge von `vm.disks`.
fn places(vm: &Vm, native: bool) -> Vec<Place> {
    let own = |d: &VmDisk| {
        let (kind, unit) = d.slot.split_once(':')?;
        let bus = kind.trim_start_matches(|c: char| c.is_ascii_alphabetic()).parse().ok()?;
        d.options.ends_with("Controller").then(|| Some(Place { class: d.options.clone(), bus, unit: unit.parse().ok()? }))?
    };
    if native && let Some(all) = vm.disks.iter().map(own).collect() {
        return all;
    }
    let order = vm.boot_order();
    let nth = |d: &VmDisk| order.iter().position(|o| o.path == d.path).unwrap_or(0);
    vm.disks.iter().map(|d| Place::sata(nth(d) / CDS[0], nth(d) % CDS[0])).collect()
}

fn add(device: &str) -> String {
    format!("<deviceChange><operation>add</operation>{device}</deviceChange>")
}

fn controllers<'a>(all: impl Iterator<Item = &'a Place>) -> String {
    let mut done = vec![];
    let mut out = String::new();
    for p in all {
        // IDE hat jede VM
        if p.class == "VirtualIDEController" || done.contains(&p.controller()) {
            continue;
        }
        done.push(p.controller());
        let shared = if p.controller() < 15000 { "<sharedBus>noSharing</sharedBus>" } else { "" };
        out += &add(&format!(
            "<device xsi:type=\"{}\"><key>{}</key><busNumber>{}</busNumber>{shared}</device>",
            esc(&p.class),
            p.controller(),
            p.bus
        ));
    }
    out
}

fn disk(i: usize, d: &VmDisk, p: &Place) -> String {
    let kib = (d.size + 1023) >> 10;
    format!(
        "<deviceChange><operation>add</operation><fileOperation>create</fileOperation><device xsi:type=\"VirtualDisk\"><key>{}</key>\
         <backing xsi:type=\"VirtualDiskFlatVer2BackingInfo\"><fileName></fileName><diskMode>persistent</diskMode>\
         <thinProvisioned>true</thinProvisioned></backing><controllerKey>{}</controllerKey><unitNumber>{}</unitNumber>\
         <capacityInKB>{kib}</capacityInKB></device></deviceChange>",
        -100 - i as i64,
        p.controller(),
        p.unit
    )
}

/// Netzwerkkarte. Ohne `connected` ist ihr Kabel gezogen.
fn nic(i: usize, class: &str, network: &str, connected: bool, mac: Option<&str>) -> String {
    let mac = mac.filter(|m| m.len() == 12 && m.is_ascii()).map(|m| {
        let pairs: Vec<_> = (0..6).map(|i| &m[2 * i..2 * i + 2]).collect();
        format!("<addressType>manual</addressType><macAddress>{}</macAddress>", pairs.join(":").to_lowercase())
    });
    add(&format!(
        "<device xsi:type=\"{class}\"><key>{}</key><backing xsi:type=\"VirtualEthernetCardNetworkBackingInfo\"><deviceName>{}</deviceName>\
         </backing><connectable><startConnected>{connected}</startConnected><allowGuestControl>true</allowGuestControl>\
         <connected>{connected}</connected></connectable>{}</device>",
        -200 - i as i64,
        esc(network),
        mac.unwrap_or_else(|| "<addressType>generated</addressType>".into())
    ))
}

fn remove(d: &Node) -> String {
    let device = format!("<device xsi:type=\"{}\"><key>{}</key></device>", d.class, d.text("key"));
    format!("<deviceChange><operation>remove</operation>{device}</deviceChange>")
}

/// Ein PC kennt oft nur Tastatur und Maus am USB. Ohne diesen Controller hat
/// die VM nur PS/2.
fn usb() -> String {
    add("<device xsi:type=\"VirtualUSBXHCIController\"><key>14000</key><busNumber>0</busNumber></device>")
}

/// Leeres Laufwerk, auch für die VMware Tools.
fn empty_cd() -> String {
    add(&format!(
        "<device xsi:type=\"VirtualCdrom\"><key>-400</key><backing xsi:type=\"VirtualCdromRemotePassthroughBackingInfo\"><deviceName></deviceName>\
         <exclusive>false</exclusive></backing><connectable><startConnected>false</startConnected><allowGuestControl>true</allowGuestControl>\
         <connected>false</connected></connectable><controllerKey>15000</controllerKey><unitNumber>{}</unitNumber></device>",
        CDS[0]
    ))
}

fn cd(unit: usize, file: &str) -> String {
    add(&format!(
        "<device xsi:type=\"VirtualCdrom\"><key>{}</key><backing xsi:type=\"VirtualCdromIsoBackingInfo\"><fileName>{}</fileName></backing>\
         <connectable><startConnected>true</startConnected><allowGuestControl>true</allowGuestControl><connected>true</connected></connectable>\
         <controllerKey>15000</controllerKey><unitNumber>{unit}</unitNumber></device>",
        -300 - unit as i64,
        esc(file)
    ))
}

fn nic_class(model: &str) -> &'static str {
    match model {
        "vmxnet3" => "VirtualVmxnet3",
        "vmxnet2" => "VirtualVmxnet2",
        "e1000" => "VirtualE1000",
        _ => "VirtualE1000e",
    }
}

/// Wo die neue VM entsteht.
struct Site {
    /// Nur bei einem vCenter zu nennen.
    host: Option<Obj>,
    pool: Obj,
    folder: Obj,
    center: (Obj, String),
    storages: Vec<Storage>,
    networks: Vec<String>,
}

impl Site {
    fn find(s: &Session, node: &str) -> Result<Self> {
        let hosts = s.list("HostSystem", &["parent", "datastore", "network", "runtime.connectionState", "runtime.inMaintenanceMode"])?;
        let host = hosts.into_iter().find(|(o, _)| !s.center || o.id == node);
        let (host, p) =
            host.context(if s.center { "Den gewählten ESXi-Host gibt es im vCenter nicht mehr" } else { "Host nicht gefunden" })?;
        // Der Host sagte nur, das gehe in diesem Zustand nicht
        ensure!(text(&p, "runtime.inMaintenanceMode") != "true", "Der ESXi-Host ist im Wartungsmodus");
        ensure!(["", "connected"].contains(&text(&p, "runtime.connectionState")), "Der ESXi-Host ist nicht mit dem vCenter verbunden");
        let compute = p.get("parent").context("Host nicht gefunden")?.obj();
        let pool = s.props(&compute, &["resourcePool"])?.get("resourcePool").context("Ressourcenpool nicht gefunden")?.obj();
        let center = datacenter(s, &host)?;
        let folder = s.props(&center.0, &["vmFolder"])?.get("vmFolder").context("Ordner für VMs nicht gefunden")?.obj();
        let storages = storages(&s.list("Datastore", &["summary", "info"])?, &p);
        let networks = networks(&s.list("Network", &["name"])?, &p);
        Ok(Self { host: s.center.then_some(host), pool, folder, center, storages, networks })
    }

    /// Wie `find`, mit dem freien Platz in diesem Augenblick. Ohne Aufforderung
    /// sieht das vCenter nur alle paar Minuten nach.
    fn fresh(s: &Session, node: &str, store: &str) -> Result<Self> {
        for (o, p) in s.list("Datastore", &["summary"])? {
            if p.get("summary").is_some_and(|x| plain(x.text("name")) == store) {
                let _ = s.call(&o, "RefreshDatastore", "");
            }
        }
        Self::find(s, node)
    }

    fn on(&self) -> String {
        self.host.as_ref().map(|h| h.xml("host")).unwrap_or_default()
    }
}

impl Target for VMware {
    fn info(&self) -> Result<Info> {
        self.with(|s| {
            if s.center {
                return Ok(Info { nodes: members(s)?, ..Info::default() });
            }
            let props = ["summary.hardware.memorySize", "summary.managementServerIp", "datastore", "network"];
            let host = s.list("HostSystem", &props)?.pop().context("Host nicht gefunden")?.1;
            Ok(Info {
                kind: "vmware",
                boot_test: true,
                image_vm: true,
                storages: storages(&s.list("Datastore", &["summary", "info"])?, &host),
                bridges: networks(&s.list("Network", &["name"])?, &host),
                vcenter: text(&host, "summary.managementServerIp").into(),
                memory: memory(&host),
                ..Info::default()
            })
        })
    }

    fn create<'a>(&'a self, vm: Vm, opt: Options, rep: &'a Report) -> Result<Box<dyn target::Build + 'a>> {
        Ok(Box::new(Build::create(self.login()?, vm, opt, rep)?))
    }
}

struct Build<'a> {
    s: Arc<Session>,
    vm: Vm,
    opt: Options,
    rep: &'a Report,
    windows: bool,
    native: bool,
    places: Vec<Place>,
    site: Site,
    /// Die neue VM und ihr Ordner auf dem Datastore
    made: Option<(Obj, String)>,
    lease: Option<Lease>,
    /// Platte → Adresse, die sie entgegennimmt
    urls: HashMap<String, String>,
    /// CDs des Rettungssystems
    files: Vec<String>,
}

impl<'a> Build<'a> {
    fn create(s: Arc<Session>, vm: Vm, opt: Options, rep: &'a Report) -> Result<Self> {
        ensure!(!opt.name.trim().is_empty(), "Name der VM fehlt");
        let site = Site::fresh(&s, &opt.node, &opt.storage)?;
        let store = site.storages.iter().find(|x| x.name == opt.storage);
        let store =
            store.with_context(|| format!("Datastore {:?} gibt es auf diesem Host nicht oder er ist nicht verfügbar", opt.storage))?;
        for n in [&opt.network, &opt.recovery_switch] {
            ensure!(n.is_empty() || site.networks.contains(n), "Netzwerk {n} gibt es auf diesem Host nicht");
        }
        ensure!(opt.recovery_vlan == 0, "Bei ESXi legt die Portgruppe das VLAN fest");
        let need: i64 = vm.disks.iter().map(|d| if d.data > 0 { d.data.min(d.size) } else { 0 }).sum();
        ensure!(need < store.free, "Auf {} sind nur {} frei, die Platten brauchen {}", store.name, human(store.free), human(need));
        let whole: i64 = vm.disks.iter().map(|d| d.size).sum();
        if whole > store.free {
            say!(rep, "Hinweis: Die Platten können auf {} wachsen, frei sind {}", human(whole), human(store.free));
        }
        let native = vm.source == "vmware" && opt.os_type.is_empty();
        let windows = if opt.os_type.is_empty() { vm.guess_os() } else { &opt.os_type } == "windows";
        let mut b = Self {
            places: places(&vm, native),
            site,
            s,
            vm,
            opt,
            rep,
            windows,
            native,
            made: None,
            lease: None,
            urls: HashMap::new(),
            files: vec![],
        };
        let r = if b.rescue() { b.empty_vm() } else { b.receive() };
        if let Err(e) = r {
            target::Build::abort(&mut b);
            return Err(e);
        }
        Ok(b)
    }

    /// Das Rettungssystem füllt die Platten.
    fn rescue(&self) -> bool {
        !self.opt.recovery_switch.is_empty()
    }

    fn uefi(&self) -> bool {
        self.vm.generation == 2
    }

    fn config(&self) -> String {
        let vm = &self.vm;
        let guest = match (self.native && !vm.os_type.is_empty(), self.windows) {
            (true, _) => &*vm.os_type,
            (_, true) => "windows9_64Guest",
            _ => "otherLinux64Guest",
        };
        let from = match &*vm.source {
            _ if self.rescue() => "Systemabbild".to_owned(),
            k => format!("Backup der {}-VM {}", target::hypervisor(k), vm.name),
        };
        let cpus = vm.cpus.max(1);
        let memory = if vm.memory_startup < 256 << 20 { 1024 } else { ((vm.memory_startup >> 20) + 3) / 4 * 4 };
        let disks: String = vm.disks.iter().zip(&self.places).enumerate().map(|(i, (d, p))| disk(i, d, p)).collect();
        // Die CDs brauchen auch ohne Platten einen SATA-Controller
        let cds = self.rescue().then(|| Place::sata(0, CDS[0]));
        let mut devices = controllers(self.places.iter().chain(&cds)) + &disks + &self.nics();
        if !self.native {
            devices += &usb();
            if !self.rescue() {
                devices += &empty_cd();
            }
        }
        // Sonst lehnt der Host Adressen aus seinem eigenen Bereich ab
        let free =
            |i| format!("<extraConfig><key>ethernet{i}.checkMACAddress</key><value xsi:type=\"xsd:string\">false</value></extraConfig>");
        let free_mac: String = if self.opt.keep_mac { (0..vm.nics.len()).map(free).collect() } else { String::new() };
        let secure = self.uefi() && vm.secure_boot;
        // Alle Kerne in einem Sockel: Windows für Arbeitsplätze nutzt höchstens zwei
        format!(
            "<name>{}</name><guestId>{}</guestId><annotation>{}</annotation><files><vmPathName>{}</vmPathName></files><numCPUs>{cpus}</numCPUs>\
             <numCoresPerSocket>{cpus}</numCoresPerSocket><memoryMB>{memory}</memoryMB>{devices}\
             {free_mac}\
             <bootOptions><efiSecureBootEnabled>{secure}</efiSecureBootEnabled></bootOptions><firmware>{}</firmware>",
            esc(&self.opt.name),
            esc(guest),
            esc(&format!("Aus Bastion wiederhergestellt: {from}")),
            esc(&format!("[{}]", self.opt.storage)),
            if self.uefi() { "efi" } else { "bios" }
        )
    }

    /// Karte für ein System, das nicht von VMware kommt.
    fn usual_nic(&self) -> &'static str {
        nic_class(if self.windows { "" } else { "vmxnet3" })
    }

    fn nics(&self) -> String {
        if self.rescue() {
            return nic(0, nic_class(""), &self.opt.recovery_switch, true, None);
        }
        let chosen = !self.opt.network.is_empty();
        let Some(net) = chosen.then_some(&self.opt.network).or(self.site.networks.first()) else {
            if !self.vm.nics.is_empty() {
                say!(self.rep, "Der Host hat kein Netzwerk: Die VM bekommt keine Netzwerkkarte");
            }
            return String::new();
        };
        let all = self.vm.nics.iter().enumerate();
        all.map(|(i, n)| {
            let class = if self.native { nic_class(&n.model) } else { self.usual_nic() };
            nic(i, class, net, chosen, self.opt.keep_mac.then_some(&n.mac))
        })
        .collect()
    }

    /// Merkt sich die VM und ihren Ordner.
    fn made(&mut self, vm: Obj) -> Result<()> {
        self.made = Some((vm.clone(), String::new()));
        let p = self.s.props(&vm, &["config.files.vmPathName"])?;
        let dir = text(&p, "config.files.vmPathName").rsplit_once('/').map_or("", |(d, _)| d).to_owned();
        self.made = Some((vm, dir));
        if self.vm.tpm {
            say!(
                self.rep,
                "Die VM hatte ein vTPM. Das gibt es auf ESXi nur mit einem Schlüsselanbieter im vCenter, die neue VM hat keines: \
                 BitLocker im Gast fragt dann nach dem Wiederherstellungsschlüssel."
            );
        }
        say!(self.rep, "VM {} auf ESXi angelegt, Platten auf {}", self.opt.name, self.opt.storage);
        Ok(())
    }

    fn empty_vm(&mut self) -> Result<()> {
        self.rep.cancel.check()?;
        let args = format!("<config>{}</config>{}{}", self.config(), self.site.pool.xml("pool"), self.site.on());
        // Nicht abbrechen: Sonst bliebe eine VM zurück, von der niemand weiß
        let r = self.s.task(&self.site.folder, "CreateVM_Task", &args, &Cancel::default(), |_| ()).context("VM anlegen")?;
        self.made(Obj::new("VirtualMachine", &r.text))
    }

    /// Legt die VM so an, dass der Host ihre Platten entgegennimmt.
    fn receive(&mut self) -> Result<()> {
        self.rep.cancel.check()?;
        let args = format!(
            "<spec xsi:type=\"VirtualMachineImportSpec\"><configSpec>{}</configSpec></spec>{}{}",
            self.config(),
            self.site.folder.xml("folder"),
            self.site.on()
        );
        let r = self.s.call(&self.site.pool, "ImportVApp", &args).context("VM anlegen")?;
        self.lease = Some(Lease::new(self.s.clone(), r.get("returnval").context("Antwort des Hosts unvollständig")?.obj()));
        let info = self.lease.as_ref().context("VM anlegen")?.ready(&self.rep.cancel).context("VM anlegen")?;
        self.made(info.get("entity").context("Host nennt die neue VM nicht")?.obj())?;
        let items = lease::disks(&info);
        ensure!(items.len() == self.places.len(), "Der Host nimmt {} von {} Platten an", items.len(), self.places.len());
        for (d, p) in self.vm.disks.iter().zip(&self.places) {
            let is = |i: &&&Node| lease::unit_of(i) == Some((&p.class, p.bus, p.unit));
            let item = items.iter().find(is).with_context(|| {
                let keys: Vec<_> = items.iter().map(|i| i.text("importKey")).collect();
                format!("Der Host nennt keine Adresse für {p:?} ({})", keys.join(", "))
            })?;
            let url = lease::url(&self.s, item);
            self.s.trust(&url, item.text("sslThumbprint"))?;
            self.urls.insert(d.path.clone(), url);
        }
        Ok(())
    }

    fn obj(&self) -> Result<&Obj> {
        Ok(&self.made.as_ref().context("die VM gibt es nicht")?.0)
    }

    fn reconfigure(&self, spec: &str) -> Result<()> {
        self.s.task(self.obj()?, "ReconfigVM_Task", &format!("<spec>{spec}</spec>"), &Cancel::default(), |_| ()).map(drop)
    }

    fn devices(&self) -> Result<Node> {
        self.s.props(self.obj()?, &["config.hardware"])?.remove("config.hardware").context("Hardware der VM nicht lesbar")
    }

    /// Wiederholt einen Schritt an der ausgeschalteten VM. Schaltet sie jemand am
    /// Host ein oder arbeitet der noch an ihr, lehnt er ihn vorübergehend ab.
    fn settled(&self, mut step: impl FnMut() -> Result<()>) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let r = match target::Build::stopped(self) {
                Ok(false) => self.s.task(self.obj()?, "PowerOffVM_Task", "", &Cancel::default(), |_| ()).map(drop),
                _ => Ok(()),
            }
            .and_then(|()| step());
            match r {
                Err(e) if matches!(fault(&e), Some("TaskInProgress" | "InvalidPowerState")) && Instant::now() < end => {
                    std::thread::sleep(Duration::from_secs(2));
                }
                r => return r,
            }
        }
    }

    fn power_on(&self) -> Result<()> {
        let vm = self.obj()?;
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            match self.s.task(vm, "PowerOnVM_Task", "", &Cancel::default(), |_| ()) {
                // Läuft sie schon, hat sie jemand am Host eingeschaltet
                Err(e) if fault(&e) == Some("InvalidPowerState") && !target::Build::stopped(self)? => return Ok(()),
                Err(e) if fault(&e) == Some("TaskInProgress") && Instant::now() < end => std::thread::sleep(Duration::from_secs(2)),
                r => return r.context("VM starten").map(drop),
            }
        }
    }

    /// Legt eine Datei in den Ordner der VM.
    fn put(&mut self, name: &str, from: &mut dyn Read) -> Result<String> {
        let dir = &self.made.as_ref().context("die VM gibt es nicht")?.1;
        let path = format!("{dir}/{name}");
        let (store, file) = split(&path).context("Ordner der VM nicht lesbar")?;
        let url = self.s.url(&format!("/folder/{}?dcPath={}&dsName={}", encode(file), encode(&self.site.center.1), encode(store)));
        self.files.push(path.clone());
        let s = self.s.clone();
        let mut pipe = Pipe::new(move |body| s.upload(Method::PUT, &url, "application/octet-stream", body));
        loop {
            self.rep.cancel.check()?;
            let mut b = vec![];
            from.take(1 << 20).read_to_end(&mut b)?;
            if b.is_empty() {
                pipe.finish()?;
                return Ok(path);
            }
            pipe.send(b)?;
        }
    }

    fn remove_files(&mut self) {
        for f in std::mem::take(&mut self.files) {
            let args = format!("<name>{}</name>{}", esc(&f), self.site.center.0.xml("datacenter"));
            if let Err(e) = self.s.task(&self.s.files, "DeleteDatastoreFile_Task", &args, &Cancel::default(), |_| ()) {
                say!(self.rep, "{f} nicht gelöscht: {e:#}");
            }
        }
    }

    /// Wartet, bis das Rettungssystem die VM ausgeschaltet hat, und nimmt ihr
    /// die CDs und das Wiederherstellungsnetz.
    fn finish_guest(&mut self) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(180);
        while !target::Build::stopped(self).unwrap_or(false) {
            ensure!(Instant::now() < end, "VM hat sich nach dem Rettungssystem nicht ausgeschaltet");
            self.rep.cancel.sleep(Duration::from_secs(2))?;
        }
        let hw = self.devices()?;
        let mut spec = String::new();
        for d in hw.all("device").filter(|d| d.class == "VirtualCdrom" || is_nic(d)) {
            spec += &remove(d);
        }
        let net = if self.opt.network.is_empty() { &self.opt.recovery_switch } else { &self.opt.network };
        spec += &nic(0, self.usual_nic(), net, !self.opt.network.is_empty(), None);
        spec += &empty_cd();
        self.settled(|| self.reconfigure(&spec)).context("Rettungsmedium entfernen")?;
        self.remove_files();
        say!(self.rep, "Rettungsmedium, Auftrag und Wiederherstellungsnetz entfernt");
        Ok(())
    }

    /// Entfernt die VM mit ihren Platten.
    fn remove(&mut self) -> Result<()> {
        if let Some(l) = self.lease.take() {
            l.abort();
        }
        let Some((vm, _)) = self.made.clone() else { return Ok(()) };
        self.settled(|| Ok(()))?;
        // Mit ihnen im Ordner bliebe er stehen
        self.remove_files();
        let gone = |s: &Session| s.props(&vm, &["name"]).is_err();
        if let Err(e) = self.settled(|| self.s.task(&vm, "Destroy_Task", "", &Cancel::default(), |_| ()).map(drop))
            && !gone(&self.s)
        {
            return Err(e);
        }
        self.made = None;
        Ok(())
    }
}

impl target::Build for Build<'_> {
    fn disk(&mut self, d: &VmDisk, size: i64) -> Result<Box<dyn DiskWriter>> {
        let url = self.urls.remove(&d.path);
        let url = url.with_context(|| format!("Platte {} steht nicht in den VM-Einstellungen des Backups", d.path))?;
        let known = self.vm.disks.iter().find(|x| x.path == d.path).map_or(0, |x| x.size);
        ensure!(size <= known, "Platte {} ist im Backup größer als in den Einstellungen der VM", d.path);
        let (s, moved) = (self.s.clone(), self.lease.as_ref().context("Der Host nimmt keine Platten mehr an")?.moved.clone());
        say!(self.rep, "Platte {} ({})", d.path, human(size));
        let (node, store) = (self.opt.node.clone(), self.opt.storage.clone());
        let send = move |body| {
            s.upload(Method::POST, &url, "application/x-vnd.vmware-streamVmdk", body).map_err(|e| {
                // Ist der Datastore voll, sagt der Host nur, dass etwas schiefging
                let site = Site::fresh(&s, &node, &store).ok();
                match site.and_then(|x| x.storages.into_iter().find(|x| x.name == store)) {
                    Some(x) if x.free < 1 << 30 => e.context(format!("Datastore {store} ist voll, frei sind noch {}", human(x.free))),
                    _ => e,
                }
            })
        };
        Ok(Box::new(Import::new(known as u64, moved, send)?))
    }

    fn boot_rescue(&mut self, iso: &mut dyn Read, ticket: &[u8]) -> Result<()> {
        let rescue = self.put("bastion-rescue.iso", iso).context("Rettungsmedium auf den Datastore legen")?;
        let ticket = medium::iso("bastion-vm.json", ticket);
        let ticket = self.put("bastion-ticket.iso", &mut &ticket[..]).context("Auftrag auf den Datastore legen")?;
        let boot = "<bootOptions><bootOrder xsi:type=\"VirtualMachineBootOptionsBootableCdromDevice\"/></bootOptions>";
        let spec = cd(CDS[0], &rescue) + &cd(CDS[1], &ticket) + boot;
        self.settled(|| self.reconfigure(&spec)).context("Rettungsmedium einlegen")?;
        self.power_on()?;
        say!(self.rep, "VM {} startet das Rettungssystem im Netzwerk {}", self.opt.name, self.opt.recovery_switch);
        Ok(())
    }

    fn stopped(&self) -> Result<bool> {
        Ok(text(&self.s.props(self.obj()?, &["runtime.powerState"])?, "runtime.powerState") == "poweredOff")
    }

    fn finish(&mut self) -> Result<String> {
        if self.rescue() {
            self.finish_guest()?;
        } else {
            self.lease.take().context("Übertragung schon beendet")?.complete().context("Platten übernehmen")?;
        }
        let order = self.vm.boot_order();
        let first = order.first().and_then(|d| self.vm.disks.iter().position(|x| x.path == d.path)).context("die VM hat keine Platte")?;
        let (place, hw) = (&self.places[first], self.devices()?);
        let on = |d: &&Node| {
            d.class == "VirtualDisk" && d.num("controllerKey") == place.controller() as i64 && d.num("unitNumber") == place.unit as i64
        };
        let key = hw.all("device").find(on).context("Startplatte nicht gefunden")?.num("key");
        let boot = format!(
            "<bootOptions><bootOrder xsi:type=\"VirtualMachineBootOptionsBootableDiskDevice\"><deviceKey>{key}</deviceKey></bootOrder></bootOptions>"
        );
        self.settled(|| self.reconfigure(&boot)).context("Startreihenfolge")?;
        // Linux nimmt sie aus der eigenen Paketquelle
        if self.windows && !self.native {
            let old: String = hw.all("device").filter(|d| d.class == "VirtualCdrom").map(remove).collect();
            match self.settled(|| self.reconfigure(&(old.clone() + &cd(CDS[0], TOOLS)))) {
                Ok(()) => say!(self.rep, "CD mit den VMware Tools eingelegt, bitte in Windows installieren"),
                Err(e) => say!(self.rep, "VMware Tools nicht eingelegt: {e:#}"),
            }
        }
        let what = format!("VM {} auf ESXi angelegt", self.opt.name);
        if !self.opt.start {
            return Ok(what);
        }
        if let Err(e) = self.power_on() {
            // Die Daten sind zurück, nur der Start fehlt
            say!(self.rep, "VM {} bleibt aus: {e:#}", self.opt.name);
            return Ok(what + ", aber nicht gestartet");
        }
        Ok(what + " und gestartet")
    }

    fn abort(&mut self) {
        if let Err(e) = self.remove() {
            say!(self.rep, "VM {} nicht entfernt: {e:#}", self.opt.name);
        }
    }

    fn check_boot(&self, end: Instant, cancel: &Cancel) -> Result<()> {
        ensure!(self.opt.test && !self.devices()?.all("device").any(is_nic), "Test-VM hat einen Netzwerkadapter");
        self.power_on()?;
        say!(self.rep, "Test-VM ohne Netzwerkkarten gestartet, warte auf VMware Tools");
        loop {
            let p = self.s.props(self.obj()?, &["runtime.powerState", "guest.toolsRunningStatus"])?;
            if text(&p, "guest.toolsRunningStatus") == "guestToolsRunning" {
                return Ok(());
            }
            ensure!(text(&p, "runtime.powerState") == "poweredOn", "Test-VM wurde vor der Gast-Rückmeldung ausgeschaltet");
            if Instant::now() > end {
                bail!("keine Antwort der VMware Tools im Gast");
            }
            cancel.sleep(Duration::from_secs(5))?;
        }
    }

    fn remove_test(&mut self) -> Result<()> {
        self.remove()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_own_places() {
        let disk = |path: &str, slot: &str, class: &str| VmDisk {
            path: path.into(),
            slot: slot.into(),
            options: class.into(),
            controller: "SCSI".into(),
            location: 1,
            ..VmDisk::default()
        };
        let mut vm = Vm {
            disks: vec![disk("b", "scsi1:3", "ParaVirtualSCSIController"), disk("a", "nvme0:0", "VirtualNVMEController")],
            ..Vm::default()
        };
        vm.disks[1].location = 0;
        let own = places(&vm, true);
        assert_eq!(own[0], Place { class: "ParaVirtualSCSIController".into(), bus: 1, unit: 3 });
        assert_eq!((own[0].controller(), own[1].controller()), (1001, 31000));
        // Fremde Hardware: SATA in Startreihenfolge
        assert_eq!(places(&vm, false), [Place::sata(0, 1), Place::sata(0, 0)]);
        vm.disks[0].options.clear();
        assert_eq!(places(&vm, true)[0], Place::sata(0, 1));
        assert_eq!(controllers([Place::sata(0, 0), Place::sata(0, 1)].iter()).matches("<device ").count(), 1);
    }
}
