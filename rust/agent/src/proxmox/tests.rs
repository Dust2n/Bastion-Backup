use super::*;
use crate::report::Log;
use std::sync::{Arc, Mutex};

const WINDOWS: &str = "agent: 1,fstrim_cloned_disks=1
balloon: 2048
bios: ovmf
boot: order=scsi1;ide2;net0
cores: 2
cpu: host
efidisk0: local-lvm:vm-101-disk-0,efitype=4m,pre-enrolled-keys=1,size=4M
ide2: local:iso/win.iso,media=cdrom,size=5G
machine: pc-q35-9.2
memory: 4096
name: win-srv
net0: virtio=BC:24:11:AA:BB:CC,bridge=vmbr0,tag=30
net10: e1000=BC:24:11:AA:BB:CD,bridge=vmbr1
ostype: win11
scsi0: local-lvm:vm-101-disk-2,discard=on,iothread=1,size=1M
scsi1: local-lvm:vm-101-disk-1,discard=on,iothread=1,size=2M,ssd=1
scsi2: local-lvm:vm-101-disk-3,backup=0,size=8M
scsihw: virtio-scsi-single
smbios1: uuid=7f1c2d3e-0000-4000-8000-000000000101
sockets: 1
tpmstate0: local-lvm:vm-101-disk-4,size=4M,version=v2.0
";
const LINUX: &str = "boot: order=virtio0\nmemory: 1024\nname: linux01\nostype: l26\nvirtio0: local:102/vm-102-disk-0.raw,size=1M\n";

type Calls = Arc<Mutex<Vec<String>>>;

/// Ein Host mit zwei VMs und einer Vorlage. Platten sind Dateien in `dir`.
fn fake(name: &str) -> (Proxmox, Calls, PathBuf) {
    let dir = std::env::temp_dir().join(format!("bastion-pve-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("net/vmbr0/bridge")).unwrap();
    std::fs::write(dir.join("mem"), "MemTotal: 33554432 kB\nMemAvailable: 16777216 kB\nSwapFree: 0 kB\n").unwrap();
    std::fs::write(dir.join("vm-102-disk-0.raw"), vec![5; 1 << 20]).unwrap();
    let (calls, d): (Calls, _) = (Arc::default(), dir.clone());
    let log = calls.clone();
    let exec = move |name: &str, args: &[&str]| -> Result<String> {
        let c = format!("{name} {}", args.join(" "));
        log.lock().unwrap().push(c.clone());
        let path = |v: &str| d.join(v.rsplit([':', '/']).next().unwrap()).display().to_string();
        Ok(match args {
            ["list"] => {
                "VMID NAME STATUS MEM(MB) BOOTDISK(GB) PID\n101 win-srv running 4096 1 7\n102 linux01 stopped 1024 1 0\n103 t stopped 1 1 0"
                    .into()
            }
            ["config", "101"] => WINDOWS.into(),
            ["config", "102"] => LINUX.into(),
            ["config", "103"] => "template: 1\nname: t".into(),
            ["config", _] if c.contains("900") && log.lock().unwrap().iter().any(|c| c.starts_with("qm create 900")) => {
                "name: btest-1".into()
            }
            ["config", _] => bail!("gibt es nicht"),
            ["status", "101"] => "status: running".into(),
            ["status", "102" | "900"] => "status: stopped".into(),
            ["listsnapshot", _] => "`-> bastion1700000000  x\n `-> vor-update  y\n `-> current".into(),
            ["status", "--content", "iso"] => "Name Type Status Total Used Available %\nlocal dir active 9 1 8 1%".into(),
            ["status", ..] => {
                "Name Type Status Total Used Available %\nlocal dir active 99999999 1 99999999 1%\nlocal-lvm lvmthin active 9 1 99999999 1%\nceph rbd active 9 1 99999999 1%"
                    .into()
            }
            ["get", "/cluster/nextid"] => "\"900\"".into(),
            ["alloc", _, _, name, ..] => {
                std::fs::write(d.join(name), b"").unwrap();
                format!("successfully created 'local-lvm:{name}'")
            }
            ["path", v] => path(v),
            ["get", "/storage/ceph", ..] => r#"{"type":"rbd","pool":"vms","namespace":"a","username":"bk"}"#.into(),
            ["get", "/storage/fremd", ..] => r#"{"type":"rbd","monhost":"192.0.2.1 192.0.2.2"}"#.into(),
            ["map", image, ..] => format!("rbd: Hinweis\n{}\n", path(image.split('@').next().unwrap())),
            ["showmapped", ..] => {
                r#"[{"name":"vm-102-disk-0","snap":"bastion17","device":"/dev/rbd7"},{"name":"vm-102-disk-0","snap":"vor-update","device":"/dev/rbd8"},{"name":"vm-1020-disk-0","snap":"bastion17","device":"/dev/rbd9"}]"#.into()
            }
            _ => String::new(),
        })
    };
    (Proxmox { exec: Arc::new(exec), net: dir.join("net"), meminfo: dir.join("mem"), pve: dir.join("pve") }, calls, dir)
}

fn report() -> Report {
    Report::new(1, Log::new(None, false))
}

fn called(c: &Calls, part: &str) -> bool {
    c.lock().unwrap().iter().any(|x| x.contains(part))
}

#[test]
fn small_parts() {
    assert_eq!(["32G", "1.5M", "512", ""].map(size), [32 << 30, 3 << 19, 512, 0]);
    assert_eq!((slot("scsi10"), slot("scsihw"), slot("net0")), (Some(("scsi", 10)), None, None));
    assert!(agent_enabled("1,fstrim_cloned_disks=1") && agent_enabled("enabled=1") && !agent_enabled("0"));
    assert_eq!(build::vm_name("Büro PC (alt)"), "B-ro-PC-alt");
    assert_eq!(build::vm_name("äöü"), "restore");
    let log = "a\nb\nkvm: cannot set up guest memory\nc\nTASK ERROR: start failed\n";
    assert_eq!(build::task_log_reason(log).unwrap(), "b; kvm: cannot set up guest memory; c");
}

#[test]
fn ceph() {
    let (h, calls, dir) = fake("ceph");
    std::fs::create_dir_all(dir.join("pve/priv/ceph")).unwrap();
    for f in ["ceph.conf", "priv/ceph/ceph.keyring"] {
        std::fs::write(dir.join("pve").join(f), "").unwrap();
    }
    let pve = dir.join("pve").display().to_string();
    // Ein Klon nennt vorn seine Vorlage. Gelöst wird das Gerät von selbst
    let m = h.map("ceph:base-100-disk-0/vm-102-disk-0", Some("bastion17"), false).unwrap();
    assert!(m.dev.ends_with("/vm-102-disk-0") && !called(&calls, "unmap"));
    let dev = m.dev.clone();
    drop(m);
    assert!(called(&calls, &format!("rbd unmap {dev}")));
    assert!(called(
        &calls,
        &format!("rbd map vms/a/vm-102-disk-0@bastion17 --id bk --conf {pve}/ceph.conf --keyring {pve}/priv/ceph/ceph.keyring --read-only")
    ));
    // Ein fremder Ceph-Cluster hat eigene Adressen
    h.map("fremd:vm-1-disk-0", None, true).unwrap();
    assert!(called(&calls, "rbd map rbd/vm-1-disk-0 --id admin --mon-host 192.0.2.1,192.0.2.2"));
    h.unmap_old("102");
    assert!(called(&calls, "rbd unmap /dev/rbd7") && !called(&calls, "unmap /dev/rbd8") && !called(&calls, "unmap /dev/rbd9"));

    assert_eq!(h.cluster(), Default::default());
    std::fs::write(dir.join("pve/corosync.conf"), "totem {\n  cluster_name: labor\n  version: 2\n}\n").unwrap();
    let (name, id) = h.cluster();
    assert_eq!((&*name, id.len()), ("labor", 16));
    std::fs::write(dir.join("pve/pve-root-ca.pem"), "andere").unwrap();
    assert_ne!(h.cluster().1, id);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reads_settings() {
    let (h, _, dir) = fake("liste");
    let vms = h.list().unwrap();
    assert_eq!(vms.iter().map(|v| &*v.name).collect::<Vec<_>>(), ["linux01", "win-srv"]);
    let w = &vms[1];
    assert_eq!((&*w.id, w.generation, w.secure_boot, w.tpm), ("7f1c2d3e-0000-4000-8000-000000000101", 2, true, true));
    assert_eq!((&*w.secure_boot_template, w.memory_minimum), ("MicrosoftWindows", 2 << 30));
    assert_eq!(
        w.nics.iter().map(|n| (&*n.name, &*n.mac, n.vlan)).collect::<Vec<_>>(),
        [("net0", "BC2411AABBCC", 30), ("net10", "BC2411AABBCD", 0)]
    );
    let disks: Vec<_> = w.disks.iter().map(|d| (&*d.slot, d.size, &*d.options)).collect();
    assert_eq!(disks, [("scsi1", 2 << 20, "discard=on,iothread=1,ssd=1"), ("scsi0", 1 << 20, "discard=on,iothread=1")]);
    assert_eq!(h.skipped(w), ["scsi2"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn freezes_and_releases() {
    let (h, calls, dir) = fake("stand");
    let (vms, rep) = (h.list().unwrap(), report());
    let mut cp = h.checkpoint(&vms[1], &rep).unwrap();
    assert_eq!(cp.consistency(), "application");
    assert!(called(&calls, "qm delsnapshot 101 bastion1700000000") && !called(&calls, "delsnapshot 101 vor-update"));
    cp.release().unwrap();
    let n = calls.lock().unwrap().iter().filter(|c| c.starts_with("qm delsnapshot 101 bastion")).count();
    assert_eq!(n, 2, "eigener Snapshot nicht entfernt");

    let mut cp = h.checkpoint(&vms[0], &rep).unwrap();
    assert_eq!(cp.consistency(), "offline");
    let d = cp.disks()[0].clone();
    let mut r = cp.open(&d).unwrap();
    let mut b = [0; 9];
    r.read_at(&mut b, 100).unwrap();
    assert_eq!((r.size(), b), (1 << 20, [5; 9]));
    cp.release().unwrap();
    assert!(called(&calls, "qm set 102 --lock backup") && called(&calls, "qm unlock 102"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn builds_with_own_hardware() {
    let (h, calls, dir) = fake("bau");
    let (vm, rep) = (h.list().unwrap().remove(1), report());
    let opt = |name: &str| Options { name: name.into(), storage: "local-lvm".into(), ..Options::default() };
    let mut b = h.create(vm.clone(), Options { keep_mac: true, ..opt("Neu 1") }, &rep).unwrap();
    assert!(called(&calls, "--name Neu-1 --ostype win11"));
    assert!(called(&calls, "--net0 virtio=BC:24:11:AA:BB:CC,bridge=vmbr0,link_down=1,tag=30"));
    let mut w = b.disk(&vm.disks[0], 2 << 20).unwrap();
    w.write_at(&[1, 2, 3], 7).unwrap();
    w.close().unwrap();
    assert!(called(&calls, "--scsi1 local-lvm:vm-900-disk-0,discard=on,iothread=1,ssd=1"));
    assert_eq!(std::fs::read(dir.join("vm-900-disk-0")).unwrap()[7..], [1, 2, 3]);
    assert!(b.finish().unwrap().starts_with("VM 900"));
    assert!(called(&calls, "--boot order=scsi1"));
    b.abort();
    assert!(called(&calls, "qm destroy 900 --purge"));

    // als Windows von Hyper-V: SATA und e1000
    calls.lock().unwrap().clear();
    let vm = Vm { source: String::new(), os_type: String::new(), ..vm };
    let b = h.create(vm, Options { network: "vmbr0".into(), ..opt("x") }, &rep).unwrap();
    assert!(called(&calls, "--net0 e1000,bridge=vmbr0,tag=30") && called(&calls, "--cpu x86-64-v2-AES"));
    drop(b);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn refuses_what_does_not_fit() {
    let (h, calls, dir) = fake("nein");
    let (vm, rep) = (h.list().unwrap().remove(0), report());
    let opt = Options { name: "x".into(), storage: "local-lvm".into(), ..Options::default() };
    let fail = |vm: &Vm, o: Options| h.create(vm.clone(), o, &rep).err().expect("nicht abgelehnt").to_string();
    assert!(fail(&vm, Options { storage: "fehlt".into(), ..opt.clone() }).contains("Speicher"));
    assert!(fail(&vm, Options { network: "vmbr9".into(), ..opt.clone() }).contains("vmbr9"));
    assert!(fail(&vm, Options { vmid: 101, ..opt.clone() }).contains("schon vergeben"));
    let big = Vm { memory_startup: 64 << 30, ..vm.clone() };
    assert!(
        format!("{:#}", h.create(big, Options { recovery_switch: "vmbr0".into(), ..opt.clone() }, &rep).err().unwrap())
            .contains("zu wenig")
    );
    assert!(!called(&calls, "qm create") && !called(&calls, "destroy"));
    // Eine Test-VM mit fremdem Namen bleibt unangetastet
    let mut b = h.create(vm, Options { test: true, name: "btest-2".into(), ..opt }, &rep).unwrap();
    assert!(b.remove_test().is_err() && !called(&calls, "destroy"));
    drop(b);
    std::fs::remove_dir_all(dir).unwrap();
}
