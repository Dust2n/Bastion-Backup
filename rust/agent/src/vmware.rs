//! VMware: Der Agent sichert die VMs eines ESXi-Hosts oder vCenters über das
//! Netz, auf dem Host selbst läuft nichts.
//!
//! Eine VM bekommt einen Snapshot ohne Arbeitsspeicher. Mit VMware Tools im
//! Gast hält der Host dafür dessen Dateisysteme an. Wie die Platten danach
//! gelesen werden, steht in `checkpoint`. Neue VMs legt `build` an.

mod build;
mod checkpoint;
mod lease;
mod medium;
mod soap;
mod stream;

use crate::report::Report;
use crate::target::{Member, Memory, Storage};
use crate::upload::lock;
use crate::vm::{Checkpoint, Host, Vm, VmDisk, VmNic};
use anyhow::{Context, Result};
use soap::{Node, Obj, Session};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub use soap::{Conn, Unconfirmed};

/// Name einer Hilfs-VM zum Lesen der Platten.
const HELPER: &str = "bastion-helper-";

pub struct VMware {
    pub conn: Conn,
    seen: Arc<Mutex<String>>,
}

type Props = HashMap<String, Node>;

impl VMware {
    pub fn new(conn: Conn) -> Self {
        Self { conn, seen: Arc::default() }
    }

    /// Das zuletzt gezeigte Zertifikat.
    pub fn seen(&self) -> String {
        lock(&self.seen).clone()
    }

    fn with<T>(&self, f: impl FnOnce(&Session) -> Result<T>) -> Result<T> {
        let s = Session::login(&self.conn, &self.seen)?;
        let r = f(&s);
        s.logout();
        r
    }

    /// Produkt und Version, etwa `VMware ESXi 7.0.3 build-21686933`.
    pub fn about(&self) -> Result<String> {
        self.with(|s| Ok(s.about.clone()))
    }

    fn login(&self) -> Result<Arc<Session>> {
        Ok(Arc::new(Session::login(&self.conn, &self.seen)?))
    }
}

fn find(s: &Session, vm: &Vm) -> Result<(Obj, Props)> {
    let all =
        s.vms(&["name", "config", "runtime.powerState", "guest.toolsRunningStatus", "snapshot", "parent", "resourcePool", "runtime.host"])?;
    let this = |p: &Props| p.get("config").is_some_and(|c| c.text("template") != "true" && id(c) == vm.id);
    all.into_iter().find(|(_, p)| this(p)).with_context(|| format!("VM {} gibt es auf dem Host nicht mehr", vm.name))
}

/// Die Kennung, die auch der Gast sieht.
fn id(config: &Node) -> &str {
    match config.text("uuid") {
        "" => config.text("instanceUuid"),
        u => u,
    }
}

fn text<'a>(p: &'a Props, k: &str) -> &'a str {
    p.get(k).map_or("", |n| &n.text)
}

/// Reihenfolge der Controller: SCSI, SATA, NVMe.
fn rank(slot: &str) -> usize {
    ["scsi", "sata", "nvme"].iter().position(|p| slot.starts_with(p)).unwrap_or(3)
}

/// Größe einer Platte in Byte.
fn capacity(d: &Node) -> i64 {
    match d.num("capacityInBytes") {
        0 => d.num("capacityInKB") << 10,
        n => n,
    }
}

/// Eine Platte oder der Grund, warum ein Snapshot sie nicht erfasst.
fn disk(d: &Node, devices: &HashMap<&str, &Node>) -> Result<VmDisk, String> {
    let label = Some(d.text("deviceInfo.label")).filter(|l| !l.is_empty()).unwrap_or("Festplatte");
    let b = d.get("backing").cloned().unwrap_or_default();
    match &*b.class {
        "VirtualDiskFlatVer2BackingInfo" | "VirtualDiskSeSparseBackingInfo" | "VirtualDiskSparseVer2BackingInfo" => {}
        "VirtualDiskRawDiskMappingVer1BackingInfo" if b.text("compatibilityMode") != "physicalMode" => {}
        "VirtualDiskRawDiskMappingVer1BackingInfo" => return Err(format!("{label} (RDM physisch)")),
        _ => return Err(format!("{label} (Art nicht unterstützt)")),
    }
    if b.text("diskMode").starts_with("independent") {
        return Err(format!("{label} (unabhängig, nicht im Snapshot)"));
    }
    let c = devices.get(d.text("controllerKey"));
    let class = c.map_or("", |c| &c.class);
    let (bus, unit) = (c.map_or(0, |c| c.num("busNumber")), d.num("unitNumber"));
    let kind = match class {
        "VirtualIDEController" => "ide",
        "VirtualAHCIController" | "VirtualSATAController" => "sata",
        "VirtualNVMEController" => "nvme",
        _ => "scsi",
    };
    Ok(VmDisk {
        path: b.text("fileName").into(),
        controller: if kind == "ide" { "IDE" } else { "SCSI" }.into(),
        controller_number: bus,
        location: unit,
        size: capacity(d),
        slot: format!("{kind}{bus}:{unit}"),
        options: class.into(),
        ..VmDisk::default()
    })
}

/// Die MAC-Adresse fehlt, solange die VM noch nie lief.
fn is_nic(d: &Node) -> bool {
    d.get("addressType").or_else(|| d.get("macAddress")).is_some()
}

/// Übersetzt eine VM in die gemeinsame Beschreibung. Dazu die Platten, die
/// ein Snapshot nicht erfasst.
fn vm_of(name: &str, c: &Node, power: &str) -> (Vm, Vec<String>) {
    let mut vm = Vm {
        id: id(c).into(),
        name: name.into(),
        state: match power {
            "poweredOn" => "Running",
            "poweredOff" => "Off",
            "suspended" => "Saved",
            p => p,
        }
        .into(),
        generation: 1,
        version: c.text("version").into(),
        path: c.text("files.vmPathName").into(),
        cpus: c.num("hardware.numCPU"),
        memory_startup: c.num("hardware.memoryMB") << 20,
        source: "vmware".into(),
        os_type: c.text("guestId").into(),
        os_name: c.text("guestFullName").into(),
        ..Vm::default()
    };
    if c.text("firmware") == "efi" {
        vm.generation = 2;
        if c.text("bootOptions.efiSecureBootEnabled") == "true" {
            vm.secure_boot = true;
            let windows = vm.os_type.to_lowercase().starts_with("win");
            vm.secure_boot_template = if windows { "MicrosoftWindows" } else { "MicrosoftUEFICertificateAuthority" }.into();
        }
    }
    let empty = Node::default();
    let hardware = c.get("hardware").unwrap_or(&empty);
    let devices: HashMap<_, _> = hardware.all("device").map(|d| (d.text("key"), d)).collect();
    let mut skipped = vec![];
    for d in hardware.all("device") {
        if d.class == "VirtualTPM" {
            vm.tpm = true;
        } else if d.class == "VirtualDisk" {
            match disk(d, &devices) {
                Ok(d) => vm.disks.push(d),
                Err(why) => skipped.push(why),
            }
        } else if is_nic(d) {
            let label = d.text("deviceInfo.label");
            let network = [d.text("backing.deviceName"), d.text("backing.port.portgroupKey")];
            vm.nics.push(VmNic {
                name: if label.is_empty() { format!("Netzwerkkarte {}", vm.nics.len() + 1) } else { label.into() },
                network: network.concat(),
                mac: d.text("macAddress").replace(':', "").to_uppercase(),
                static_mac: d.text("addressType") == "manual",
                model: d.class.trim_start_matches("Virtual").to_lowercase(),
                ..VmNic::default()
            });
        }
    }
    // IDE bleibt IDE, alle anderen Controller zählen als SCSI durch
    let key = |d: &VmDisk| (rank(&d.slot), d.controller_number);
    let mut keys: Vec<_> = vm.disks.iter().filter(|d| d.controller == "SCSI").map(key).collect();
    keys.sort_unstable();
    keys.dedup();
    for d in vm.disks.iter_mut().filter(|d| d.controller == "SCSI") {
        d.controller_number = keys.iter().position(|k| *k == key(d)).unwrap_or(0) as i64;
    }
    vm.disks = vm.boot_order();
    (vm, skipped)
}

/// Hilfs-VM, die vCenter in jedem Cluster selbst anlegt („vSphere Cluster
/// Services“). Der Name allein genügt nicht, so kann auch eine eigene VM heißen.
fn is_vcls(name: &str, config: &Node) -> bool {
    let (by, kind) = (config.text("managedBy.extensionKey"), config.text("managedBy.type"));
    by == "com.vmware.vim.eam" && kind == "cluster-agent" || !by.is_empty() && name.starts_with("vCLS")
}

/// Ein vCenter maskiert in Namen `/`, `\` und `%`.
fn plain(name: &str) -> String {
    name.replace("%2f", "/").replace("%2F", "/").replace("%5c", "\\").replace("%5C", "\\").replace("%25", "%")
}

/// Die ESXi-Hosts eines vCenters. Was der Benutzer nicht sehen darf, fehlt.
fn members(s: &Session) -> Result<Vec<Member>> {
    let clusters = s.list("ClusterComputeResource", &["name"])?;
    let stores = s.list("Datastore", &["summary", "info"])?;
    let nets = s.list("Network", &["name"])?;
    let props = [
        "name",
        "parent",
        "runtime.connectionState",
        "runtime.inMaintenanceMode",
        "summary.config.product.fullName",
        "summary.hardware.memorySize",
        "datastore",
        "network",
    ];
    let one = |(o, p): &(Obj, Props)| Member { storages: storages(&stores, p), bridges: networks(&nets, p), ..member(o, p, &clusters) };
    let mut out: Vec<_> = s.list("HostSystem", &props)?.iter().map(one).collect();
    out.sort_by_key(|m| m.name.to_lowercase());
    Ok(out)
}

/// Speicher eines Hosts für neue VMs, der mit dem meisten Platz zuerst.
fn storages(all: &[(Obj, Props)], host: &Props) -> Vec<Storage> {
    let own = all.iter().filter(|(o, _)| host.get("datastore").is_some_and(|l| l.refers(o)));
    let mut out: Vec<_> = own.filter_map(|(_, p)| storage(p)).collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.free));
    out
}

fn storage(p: &Props) -> Option<Storage> {
    let s = p.get("summary").filter(|s| s.text("accessible") == "true" && ["", "normal"].contains(&s.text("maintenanceMode")))?;
    let ssd = p.get("info").and_then(|i| i.get("vmfs")).and_then(|v| v.text("ssd").parse().ok());
    Some(Storage { name: plain(s.text("name")), kind: s.text("type").into(), free: s.num("freeSpace"), ssd })
}

/// Netze eines Hosts. Portgruppen verteilter Switches verlangen andere Angaben,
/// als ein Name sie gibt, und fehlen deshalb.
fn networks(all: &[(Obj, Props)], host: &Props) -> Vec<String> {
    let own = all.iter().filter(|(o, _)| o.kind == "Network" && host.get("network").is_some_and(|l| l.refers(o)));
    let mut out: Vec<_> = own.map(|(_, p)| plain(text(p, "name"))).collect();
    out.sort_by_key(|n| n.to_lowercase());
    out
}

fn memory(host: &Props) -> Option<Memory> {
    text(host, "summary.hardware.memorySize").parse().ok().map(|total| Memory { total, most: total })
}

/// Das Rechenzentrum, in dem ein Objekt liegt, und sein Pfad mit allen Ordnern.
fn datacenter(s: &Session, from: &Obj) -> Result<(Obj, String)> {
    let (mut at, mut center, mut path) = (from.clone(), None, vec![]);
    for _ in 0..30 {
        let p = s.props(&at, &["parent", "name"])?;
        if at.kind == "Datacenter" {
            center = Some(at.clone());
        }
        let Some(up) = p.get("parent").map(Node::obj).filter(|o| !o.id.is_empty()) else { break };
        if center.is_some() {
            path.insert(0, plain(text(&p, "name")));
        }
        at = up;
    }
    Ok((center.context("Rechenzentrum nicht gefunden")?, path.join("/")))
}

fn member(host: &Obj, p: &Props, clusters: &[(Obj, Props)]) -> Member {
    let parent = text(p, "parent");
    let cluster = clusters.iter().find(|(o, _)| !parent.is_empty() && o.id == parent);
    Member {
        id: host.id.clone(),
        name: plain(text(p, "name")),
        version: text(p, "summary.config.product.fullName").into(),
        cluster: cluster.map(|(_, c)| plain(text(c, "name"))).unwrap_or_default(),
        cluster_id: cluster.map(|(o, _)| o.id.clone()).unwrap_or_default(),
        online: text(p, "runtime.connectionState") == "connected",
        maintenance: text(p, "runtime.inMaintenanceMode") == "true",
        memory: memory(p),
        ..Member::default()
    }
}

/// Zerlegt `[Datastore] pfad`.
fn split(path: &str) -> Option<(&str, &str)> {
    path.strip_prefix('[')?.split_once(']').map(|(d, p)| (d, p.trim_start()))
}

fn encode(s: &str) -> String {
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"-._~/".contains(&b);
    s.bytes().fold(String::new(), |o, b| if keep(b) { o + &char::from(b).to_string() } else { o + &format!("%{b:02X}") })
}

impl Host for VMware {
    fn list(&self) -> Result<Vec<Vm>> {
        let (center, all) = self.with(|s| Ok((s.center, s.vms(&["name", "config", "runtime.powerState", "runtime.host"])?)))?;
        let mut out: Vec<_> = all
            .iter()
            .filter(|(_, p)| !text(p, "name").starts_with(HELPER))
            .filter_map(|(_, p)| Some((p, p.get("config").filter(|c| c.text("template") != "true")?)))
            .filter(|(p, c)| !is_vcls(text(p, "name"), c))
            .map(|(p, c)| {
                let node = if center { text(p, "runtime.host").into() } else { String::new() };
                Vm { node, ..vm_of(text(p, "name"), c, text(p, "runtime.powerState")).0 }
            })
            .collect();
        out.sort_by_key(|v| v.name.to_lowercase());
        Ok(out)
    }

    fn skipped(&self, vm: &Vm) -> Vec<String> {
        let r = self.with(|s| find(s, vm));
        r.ok().and_then(|(_, p)| Some(vm_of("", p.get("config")?, "").1)).unwrap_or_default()
    }

    fn checkpoint<'a>(&'a self, vm: &Vm, rep: &Report) -> Result<Box<dyn Checkpoint + 'a>> {
        Ok(Box::new(checkpoint::Frozen::new(self.login()?, vm, rep)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_out_vcls() {
        let config = |by: &str| Node::parse(&format!("<config>{by}</config>")).unwrap();
        let managed =
            |by: &str, kind: &str| config(&format!("<managedBy><extensionKey>{by}</extensionKey><type>{kind}</type></managedBy>"));
        assert!(is_vcls("vCLS-935da032", &managed("com.vmware.vim.eam", "cluster-agent")));
        assert!(is_vcls("umbenannt", &managed("com.vmware.vim.eam", "cluster-agent")));
        assert!(is_vcls("vCLS-1", &managed("com.vmware.vcls", "")));
        // Eigene VMs bleiben, auch wenn sie so heißen oder zu einer Erweiterung gehören
        assert!(!is_vcls("vCLS-test", &config("")));
        assert!(!is_vcls("web01", &managed("com.example.backup", "vm")));
    }

    #[test]
    fn names_hosts_and_clusters() {
        let props = |all: &[(&str, &str)]| -> Props {
            all.iter().map(|(k, v)| ((*k).to_owned(), Node::parse(&format!("<val>{v}</val>")).unwrap())).collect()
        };
        let clusters = [(Obj::new("ClusterComputeResource", "domain-c8"), props(&[("name", "Halle 1%2f2")]))];
        let host = |all: &[(&str, &str)]| member(&Obj::new("HostSystem", "host-1"), &props(all), &clusters);
        let m = host(&[
            ("name", "esx01"),
            ("parent", "domain-c8"),
            ("runtime.connectionState", "connected"),
            ("runtime.inMaintenanceMode", "true"),
        ]);
        assert_eq!((&*m.id, &*m.name, &*m.cluster, &*m.cluster_id), ("host-1", "esx01", "Halle 1/2", "domain-c8"));
        assert!(m.online && m.maintenance);
        // Ein Host ohne Cluster hat trotzdem ein übergeordnetes Objekt
        let m = host(&[("name", "esx02"), ("parent", "domain-s9"), ("runtime.connectionState", "notResponding")]);
        assert_eq!((&*m.cluster, &*m.cluster_id, m.online, m.maintenance), ("", "", false, false));
        // Ohne Rechte auf den Cluster fehlt der Verweis
        assert_eq!(host(&[("name", "esx03")]).cluster, "");
    }

    #[test]
    fn offers_only_what_a_host_has() {
        let node = |x: &str| Node::parse(x).unwrap();
        let store = |id: &str, free: i64, ok: bool| {
            let x = format!("<s><name>lab%2f{id}</name><type>NFS</type><accessible>{ok}</accessible><freeSpace>{free}</freeSpace></s>");
            (Obj::new("Datastore", id), Props::from([("summary".into(), node(&x))]))
        };
        let net = |kind: &str, id: &str| (Obj::new(kind, id), Props::from([("name".into(), node(&format!("<n>{id}</n>")))]));
        let host = Props::from([
            ("datastore".into(), node("<v><r type=\"Datastore\">d1</r><r type=\"Datastore\">d2</r><r type=\"Datastore\">d3</r></v>")),
            ("network".into(), node("<v><r type=\"Network\">n1</r><r type=\"DistributedVirtualPortgroup\">n2</r></v>")),
            ("summary.hardware.memorySize".into(), node("<m>1024</m>")),
        ]);
        let all = [store("d1", 1, true), store("d2", 2, true), store("d3", 3, false), store("d4", 4, true)];
        let names: Vec<_> = storages(&all, &host).into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["lab/d2", "lab/d1"]);
        let nets = [net("Network", "n1"), net("DistributedVirtualPortgroup", "n2"), net("Network", "n3")];
        assert_eq!(networks(&nets, &host), ["n1"]);
        assert_eq!(memory(&host).map(|m| m.most), Some(1024));
        // Ohne Rechte auf den Host fehlen die Listen
        assert!(storages(&all, &Props::new()).is_empty() && networks(&nets, &Props::new()).is_empty());
    }

    #[test]
    fn maps_settings() {
        let disk = |key: i32, ctl: i32, unit: i32, file: &str, mode: &str| {
            format!(
                r#"<device xsi:type="VirtualDisk"><key>{key}</key><deviceInfo><label>Hard disk {key}</label></deviceInfo>
                <backing xsi:type="VirtualDiskFlatVer2BackingInfo"><fileName>{file}</fileName><diskMode>{mode}</diskMode></backing>
                <controllerKey>{ctl}</controllerKey><unitNumber>{unit}</unitNumber><capacityInKB>1024</capacityInKB></device>"#
            )
        };
        let ctl = |class: &str, key: i32, bus: i32| {
            format!(r#"<device xsi:type="{class}"><key>{key}</key><busNumber>{bus}</busNumber></device>"#)
        };
        let xml = [
            r#"<config xmlns="urn:vim25" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><guestId>windows2019srv_64Guest</guestId>
            <uuid>4210-abcd</uuid><firmware>efi</firmware><bootOptions><efiSecureBootEnabled>true</efiSecureBootEnabled></bootOptions>
            <hardware><numCPU>4</numCPU><memoryMB>8192</memoryMB>"#
                .to_owned(),
            ctl("VirtualAHCIController", 15000, 0),
            ctl("ParaVirtualSCSIController", 1001, 1),
            ctl("VirtualLsiLogicSASController", 1000, 0),
            disk(2001, 1001, 0, "[ds1] w/w_1.vmdk", "persistent"),
            disk(2000, 1000, 0, "[ds1] w/w.vmdk", "persistent"),
            disk(3000, 15000, 0, "[ds1] w/w_2.vmdk", "persistent"),
            disk(2002, 1000, 1, "[ds1] w/ind.vmdk", "independent_persistent"),
            r#"<device xsi:type="VirtualVmxnet3"><key>4000</key><backing xsi:type="VirtualEthernetCardNetworkBackingInfo">
            <deviceName>VM Network</deviceName></backing><addressType>assigned</addressType><macAddress>00:50:56:aa:bb:cc</macAddress></device>
            <device xsi:type="VirtualE1000e"><key>4001</key><addressType>generated</addressType></device>
            <device xsi:type="VirtualTPM"><key>11000</key></device></hardware></config>"#
                .to_owned(),
        ]
        .concat();
        let (vm, skipped) = vm_of("web01", &Node::parse(&xml).unwrap(), "poweredOn");
        assert_eq!((&*vm.id, &*vm.state, vm.generation, vm.cpus, vm.memory_startup), ("4210-abcd", "Running", 2, 4, 8 << 30));
        assert_eq!((&*vm.secure_boot_template, vm.tpm), ("MicrosoftWindows", true));
        assert_eq!(skipped, ["Hard disk 2002 (unabhängig, nicht im Snapshot)"]);
        let disks: Vec<_> = vm.disks.iter().map(|d| (&*d.path, &*d.slot, &*d.options, d.controller_number)).collect();
        assert_eq!(
            disks,
            [
                ("[ds1] w/w.vmdk", "scsi0:0", "VirtualLsiLogicSASController", 0),
                ("[ds1] w/w_1.vmdk", "scsi1:0", "ParaVirtualSCSIController", 1),
                ("[ds1] w/w_2.vmdk", "sata0:0", "VirtualAHCIController", 2),
            ]
        );
        assert_eq!((&*vm.nics[0].mac, &*vm.nics[0].network, &*vm.nics[0].model), ("005056AABBCC", "VM Network", "vmxnet3"));
        assert_eq!((vm.nics.len(), &*vm.nics[1].mac, &*vm.nics[1].model), (2, "", "e1000e"));
    }
}
