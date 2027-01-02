#!/usr/bin/env python3
"""Prüft VMs, ganze Systeme, Import, VMware, Rettungssystem und Netzwerkstart.

  sudo rust/vmtest.py ORDNER SERVER GO-AGENT [GO-SERVER]

ORDNER darf es noch nicht geben. Der Test spielt die Hosts und Agents selbst
und läuft in einem eigenen Netz ohne Verbindung nach außen. SERVER kann auch
der Go-Server sein: So zeigt sich, ob sich beide gleich verhalten. Mit
GO-SERVER öffnet er danach denselben Datenordner und muss dasselbe antworten.
"""
import hashlib, io, os, shutil, socket, sqlite3, sys, tarfile, time, zipfile

if "BASTION_NETZ" not in os.environ:
    net = "ip link set lo up; ip link add d0 type dummy; ip addr add 192.0.2.10/24 dev d0; ip link set d0 up; ip route add default via 192.0.2.1"
    os.environ["BASTION_NETZ"] = "1"
    os.execvp("unshare", ["unshare", "-n", "sh", "-c", net + '; exec "$@"', "sh", sys.executable, *sys.argv])

from hilfen import *

port(18473)
GIB = 1 << 30
HARDWARE = {"manufacturer": "Firma", "model": "Modell 1", "serial": "S1"}


def sql(query, *args):
    db = sqlite3.connect(p.DATA + "/bastion.db", timeout=20)
    with db:
        rows = db.execute(query, args).fetchall()
    db.close()
    return rows


def one(query, *args):
    return (sql(query, *args) or [(None,)])[0][0]


class Agent:
    """Spielt einen angemeldeten Rechner."""

    def __init__(self, id, os="windows", secret="geheim", ago=0, **more):
        self.auth = f"agent:{id}:{secret}"
        self.info = {"hostname": id.upper(), "os": os, "arch": "amd64", "version": "9.9.9", "machine_id": id * 4, "macs": [], "ips": ["192.0.2.50"]}
        cols = {"id": id, "hostname": id.upper(), "os": os, "arch": "amd64", "secret_hash": hashlib.sha256(secret.encode()).hexdigest(),
                "enrolled": int(time.time()), "last_seen": int(time.time()) - ago, "machine_id": id * 4, **more}
        sql(f"INSERT INTO agents({','.join(cols)}) VALUES({','.join('?' * len(cols))})", *cols.values())

    def call(self, method, path, body=None, timeout=30):
        req = urllib.request.Request(p.BASE + path, method=method, headers={"Authorization": "Bearer " + self.auth},
                                     data=None if method == "GET" else json.dumps(body or {}).encode())
        try:
            with p.Server().web.open(req, timeout=timeout) as r:
                b = r.read()
                return r.status, json.loads(b) if b else None
        except urllib.error.HTTPError as e:
            return e.code, e.read().decode()

    def poll(self, **more):
        """Der nächste Auftrag, None wenn keiner da ist, oder der Fehlercode."""
        try:
            code, x = self.call("POST", "/api/agent/poll", {**self.info, **more}, 1.5)
        except (TimeoutError, socket.timeout):
            return None
        return x if code < 300 else code

    def job(self, typ, **more):
        j = p.until(f"Auftrag {typ}", lambda: self.poll(**more), 10)
        assert isinstance(j, dict) and j["type"] == typ, j
        return j

    def result(self, job, success=True, **more):
        code, x = self.call("POST", f"/api/agent/jobs/{job}/result", {"success": success, "message": "ok" if success else "ging nicht", **more})
        assert code < 300, (code, x)

    def ticket(self, job):
        code, t = self.call("POST", f"/api/agent/jobs/{job}/guest")
        assert code == 200 and t["image_vm"] and t["token"], t
        guest = Agent.__new__(Agent)
        guest.auth = "restore:" + t["token"]
        return guest


def snapshot(id, agent, kind="image", time=100, **more):
    s = {"id": id, "agent_id": agent, "hostname": agent.upper(), "kind": kind, "os": "windows", "time": "2026-12-01T10:00:00Z", **more}
    sql("INSERT INTO snapshots(id,agent_id,plan_id,time,kind,data,files,bytes,new_bytes) VALUES(?,?,0,?,?,?,0,0,0)", id, agent, time, kind, json.dumps(s))
    return s


IMAGE = {"volumes": [{"key": "C:", "tree": []}], "layout": {"firmware": "bios", "disks": [{"style": "mbr", "size": 64 * GIB, "system": True, "partitions": [
    {"role": "system", "volume": "C:", "size": 63 * GIB}]}]}}
HYPERV = {"kind": "hyperv", "cluster": "lab", "image_vm": True, "boot_test": True, "image_boot_test": True, "csvs": [{"id": "csv1", "free": 1 << 40}],
          "switches": ["netz"]}
PROXMOX = {"kind": "proxmox", "image_vm": True, "boot_test": True, "bridges": ["vmbr0"], "storages": [{"name": "thin", "type": "lvmthin"}]}


# Stunden ohne Meldung, Abbruch angefordert, was daraus werden muss
STALLED = [(29, 1, "canceled"), (29, 0, "running"), (0, 1, "running"), (49, 0, "failed")]


def stalled(s):
    """Der Zeitplan räumt sie in der nächsten Minute auf."""
    now = int(time.time())
    for i, (hours, cancel, _) in enumerate(STALLED):
        sql("INSERT INTO jobs(id,agent_id,plan_id,type,params,status,created,started,updated,cancel) VALUES(?,'weg',0,'restore_image','{}','running',?,?,?,?)", 8000 + i,
            now - 50 * 3600, now - 50 * 3600, now - hours * 3600, cancel)
        sql("INSERT INTO restore_tokens(hash,job_id,snapshot_id,agent_id,expires) VALUES(?,?,'x','weg',?)", str(i), 8000 + i, now + 9999)
    sql("INSERT INTO jobs(id,agent_id,plan_id,type,params,status,created) VALUES(8010,'weg',0,'test_vm','{}','queued',?)", now - 3700)


def check_stalled():
    for i, (*_, want) in enumerate(STALLED):
        got = one("SELECT status FROM jobs WHERE id=?", 8000 + i), one("SELECT COUNT(*) FROM restore_tokens WHERE job_id=?", 8000 + i)
        assert got == (want, int(want == "running")), (STALLED[i], got)
    assert one("SELECT status FROM jobs WHERE id=8010") == "failed"


def new_vms(s):
    hv, pve = Agent("hv", vm_target=json.dumps(HYPERV)), Agent("pve", "linux", vm_target=json.dumps(PROXMOX))
    Agent("quelle", ago=3600)
    snapshot("img", "quelle", **IMAGE)
    assert {t["agent_id"] for t in s.get("/api/vm-targets")} == {"hv", "pve"}
    snapshot("vms", "hv", "vm", volumes=[{"key": "web1", "tree": []}, {"key": "web2", "tree": []}])
    assert {x["id"]: x["vms"] for x in s.get("/api/snapshots")} == {"vms": ["web1", "web2"], "img": None}
    sql("DELETE FROM snapshots WHERE id='vms'")
    page = s.get("/api/snapshots/img")
    assert page["required_disk"] > 0 and page["system_disk"]["size"] == 64 * GIB and len(page["image_disks"]) == 1 and not page["image_error"], page

    # Ein importiertes Abbild darf als neue Maschine sofort ans Netz, eine VM aus einem Host-Backup nicht
    snapshot("fremd", "quelle", imported="Acronis", **IMAGE)
    snapshot("vms", "hv", "vm", volumes=[{"key": "web1", "fs": "hyperv", "tree": []}])
    new = {"agent_id": "hv", "network": "netz", "restore_mode": "new"}
    fremd = {**new, "recovery_switch": "netz", "cpus": 4, "memory_mib": 8192}
    nr = s.call("POST", "/api/snapshots/fremd/restore-vm", fremd)["job_id"]
    assert hv.job("restore_vm")["params"]["network"] == "netz"
    x = hv.ticket(nr).call("POST", f"/api/agent/jobs/{nr}/identity")[1]
    assert x["agent_id"] not in ("", "quelle") and x["secret"] and x["clone_of"] == "quelle", x
    hv.result(nr, False)
    sql("DELETE FROM agents WHERE id=?", x["agent_id"])
    refused(400, s, "POST", "/api/snapshots/fremd/restore-vm", {**fremd, "restore_mode": "replace"})
    assert "im Gast einrichten" in refused(400, s, "POST", "/api/snapshots/vms/restore-vm", {**new, "volume": "web1"})
    sql("DELETE FROM snapshots WHERE id IN ('fremd','vms')")

    url, on_hv = "/api/snapshots/img/restore-vm", {"agent_id": "hv", "recovery_switch": "netz", "cpus": 4, "memory_mib": 8192}
    cluster, on_pve = {**on_hv, "cluster": "lab", "csv": "csv1"}, {**on_hv, "agent_id": "pve", "recovery_switch": "vmbr0", "storage": "thin"}
    for bad in ({**cluster, "csv": "x"}, {**cluster, "cluster": "x"}, {**cluster, "recovery_switch": "x"}, {**on_pve, "recovery_switch": "netz"},
                {**on_pve, "csv": "x", "cluster": "x"}, {**on_pve, "storage": ""}, {**on_hv, "agent_id": "quelle"}, {**on_hv, "cpus": 0}, {**on_hv, "keep_mac": True}):
        refused(400, s, "POST", url, bad)
    s.call("POST", url, on_pve)
    assert pve.job("restore_vm")["params"]["storage"] == "thin"
    # Speicher und Arbeitsspeicher, wie sie ein einzelner Host meldet
    host = {**HYPERV, "cluster": "", "csvs": [], "storages": [{"name": "D:\\Hyper-V", "type": "NTFS", "free": 1 << 40}], "memory": 8 * GIB, "memory_max": 4 * GIB}
    sql("UPDATE agents SET vm_target=? WHERE id='hv'", json.dumps(host))
    assert "höchstens 4096 MB" in refused(400, s, "POST", url, on_hv)
    refused(400, s, "POST", url, {**on_hv, "memory_mib": 4096, "storage": "E:\\Hyper-V"})
    s.call("POST", url, {**on_hv, "memory_mib": 4096, "storage": "D:\\Hyper-V"})
    params = hv.job("restore_vm")["params"]
    assert params["path"] == "D:\\Hyper-V" and "storage" not in params, params
    sql("UPDATE agents SET vm_target=? WHERE id='hv'", json.dumps(HYPERV))
    id = s.call("POST", url, cluster)["job_id"]
    j = hv.job("restore_vm")
    assert j["id"] == id and j["params"]["name"] == "QUELLE-restore" and j["params"]["csv"] == "csv1", j
    base = f"/api/agent/jobs/{id}/"
    guest = hv.ticket(id)
    assert guest.call("GET", base + "guest")[0] == 403 and hv.call("POST", base + "guest")[0] == 409
    assert guest.call("GET", "/api/agent/chunks/" + "a" * 64)[0] == 403
    assert guest.call("GET", "/api/rescue/info")[1]["snapshot"]["id"] == "img"
    guest.call("POST", base + "progress", {"percent": 73, "log": ["Zeile aus der VM"]})
    guest.result(id)
    state = hv.call("GET", base + "guest")[1]
    assert state["progress"]["percent"] == 73 and state["result"]["success"], state
    assert guest.call("GET", "/api/rescue/info")[0] != 200, "Ticket gilt nach dem Ende"
    hv.result(id, False)
    assert "Zeile aus der VM" in job(s, "failed", id)["log"]
    p.step("Neue VM aus einem Systemabbild: Ziele geprüft, Ticket nur einmal, Fortschritt und Ergebnis kommen an")


def identities(s):
    host = Agent("host")
    for mode in ("test", "new", "replace", "failed", "reconnected", "canceled"):
        id, snap = "o" + mode, "s" + mode
        orig = Agent(id, ago=3600)
        orig.info["hardware"] = HARDWARE
        snapshot(snap, id, **IMAGE)
        intent = mode if mode in ("test", "new") else "replace"
        job = 9000 + len(mode)
        sql("INSERT INTO jobs(id,agent_id,plan_id,type,status,params,created,started,updated) VALUES(?,'host',0,'restore_vm','running',?,?,?,?)", job,
            json.dumps({"snapshot_id": snap, "recovery_switch": "netz", "restore_mode": intent, "name": "kopie"}), *[int(time.time())] * 3)
        guest, base = host.ticket(job), f"/api/agent/jobs/{job}/"
        code, x = guest.call("POST", base + "identity")
        assert code == 200, x
        assert orig.call("POST", base + "identity")[0] == 403 and guest.call("POST", "/api/agent/jobs/1/identity")[0] == 403
        if mode == "test":
            assert not x["agent_id"] and not x["secret"], "Test bekam eine Identität"
        elif mode == "new":
            assert x["agent_id"] != id and x["clone_of"] == id
            again = guest.call("POST", base + "identity")[1]
            assert again["agent_id"] == x["agent_id"] and again["secret"] != x["secret"]
            x = again
        else:
            assert x["agent_id"] == id
        vm = Agent.__new__(Agent)
        vm.auth, vm.info = f"agent:{x['agent_id']}:{x['secret']}", {**orig.info, "machine_id": "neu", "restored": {"job_id": job, "snapshot_id": snap}}
        if intent == "replace":
            assert vm.poll() == 401, "vor dem Ende übernommen"
            seen = one("SELECT last_seen FROM agents WHERE id=?", id)
            if mode == "reconnected":
                sql("UPDATE agents SET last_seen=? WHERE id=?", seen + 1000, id)
            if mode == "canceled":
                sql("UPDATE jobs SET cancel=1 WHERE id=?", job)
        if mode == "canceled":
            assert guest.call("POST", base + "result", {"success": True})[0] == 401, "Ticket gilt nach dem Abbruch"
        else:
            guest.result(job)
        if mode == "reconnected":
            assert not host.call("GET", base + "guest")[1]["result"]["success"], "Original meldete sich, trotzdem erfolgreich"
        host.result(job, mode != "failed")
        if mode == "new":
            assert vm.poll() is None
            report = next(r for r in s.get("/api/restores") if r["job_id"] == job)["report"]
            assert report["first_boot"]["agent_id"] == x["agent_id"], report
        elif mode == "replace":
            assert vm.poll() is None and orig.poll() == 401, "Übernahme ging nicht"
        elif intent == "replace":
            assert vm.poll() == 401 and orig.poll() is None, mode

    # Ohne Kennung nur, wenn im Backup kein Agent steckt
    for job, report in ((9101, {}), (9102, {"agentless": True})):
        sql("INSERT INTO jobs(id,agent_id,plan_id,type,status,params,created,started,updated) VALUES(?,'host',0,'restore_vm','running',?,?,?,?)", job,
            json.dumps({"snapshot_id": "snew", "recovery_switch": "netz", "restore_mode": "new", "name": "ohne"}), *[int(time.time())] * 3)
        guest = host.ticket(job)
        guest.call("POST", f"/api/agent/jobs/{job}/result", {"success": True, "report": report})
        assert host.call("GET", f"/api/agent/jobs/{job}/guest")[1]["result"]["success"] == bool(report), job
        host.result(job, bool(report))

    # Kopie auf anderer Hardware, während das Original läuft
    orig = Agent("doppelt")
    kopie = Agent.__new__(Agent)
    kopie.auth, kopie.info = orig.auth, {**orig.info, "machine_id": "andere"}
    x = kopie.job("identity")["params"]
    assert x["agent_id"] != "doppelt" and x["clone_of"] == "doppelt"
    kopie.auth = f"agent:{x['agent_id']}:{x['secret']}"
    assert kopie.poll() is None and orig.poll() is None
    # Beide mit derselben Windows-SID, die Kopie ist eine VM auf einem bekannten Host
    seen = lambda kind: [x for x in s.get("/api/identity-notices") if x["kind"] == kind]
    klone = lambda: [y["id"] for y in seen("clone")]
    assert x["agent_id"] in klone() and not seen("sid")
    orig.info["sid"] = kopie.info["sid"] = "S-1-5-21-1-2-3"
    kopie.info.update(os="windows", os_version="Windows 11 Pro", macs=["00:15:5d:00:00:07"], hardware={"virtual": "Hyper-V"})
    wirt = Agent("wirt")
    vm = {"id": "v1", "name": "Kopie", "state": "Running", "nics": [{"mac": "00155D000007"}]}
    aus = {"id": "v2", "name": "Aus", "state": "Running", "os_name": "Windows Server 2025"}
    wirt.info["vms"] = [vm, aus]
    assert [a.poll() for a in (orig, kopie, wirt)] == [None] * 3
    del aus["os_name"]
    wirt.poll()
    assert [y["id"] for y in seen("sid")[0]["systems"]] == ["doppelt", x["agent_id"]] and x["agent_id"] not in klone()
    # Der Hinweis bleibt, auch wenn eines lange aus ist
    sql("UPDATE agents SET last_seen=last_seen-90*86400 WHERE id='doppelt'")
    assert seen("sid")
    orig.poll()
    assert {v["name"]: v["os"] for v in s.get("/api/agents/wirt")["vms"]} == {"Kopie": "Windows 11 Pro", "Aus": "Windows Server 2025"}
    # Am Host gelöscht: Ohne Backup verschwindet sie aus der Liste
    wirt.info["vms"] = [vm]
    wirt.poll()
    gone = lambda: {v["name"]: v["gone"] > 0 for v in s.get("/api/agents/wirt")["vms"]}
    assert gone() == {"Kopie": False}, gone()
    # Hosts eines Clusters stehen zusammen
    wirt.info["vm_target"] = {"kind": "proxmox", "cluster": "labor", "cluster_id": "ab12"}
    wirt.poll()
    row = next(a for a in s.get("/api/agents") if a["id"] == "wirt")
    assert (row["cluster_id"], row["cluster_name"]) == ("ab12", "labor"), row
    # Ein vCenter nennt seine ESXi-Hosts und wo eine VM liegt
    assert row["nodes"] is None, row["nodes"]
    nodes = [{"id": "host-1", "name": "esx01", "version": "VMware ESXi 7.0.3", "cluster": "CL", "cluster_id": "domain-c8", "online": True, "maintenance": False}]
    offer = {"storages": [{"name": "nfs", "type": "NFS", "free": 1 << 40}], "bridges": ["LAN"], "memory": 8 * GIB, "memory_max": 8 * GIB}
    wirt.info["vm_target"] = {"kind": "", "nodes": [{**nodes[0], **offer}, {**nodes[0], **offer, "id": "host-2", "name": "esx02", "maintenance": True}, {**nodes[0], "id": "host-3"}]}
    wirt.info["vms"] = [{**vm, "node": "host-1"}]
    wirt.poll()
    row = next(a for a in s.get("/api/agents") if a["id"] == "wirt")
    assert (row["nodes"][0], row["vms"][0]["node"], row["cluster_id"]) == (nodes[0], "host-1", ""), row
    # Jeder seiner Hosts ist ein Ziel, den Auftrag bekommt das vCenter
    seen = [(t["node"], t["hostname"], t["online"]) for t in s.get("/api/vm-targets") if t["agent_id"] == "wirt"]
    assert seen == [("host-1", "esx01", True), ("host-2", "esx02", False)], seen
    url = "/api/snapshots/img/restore-vm"
    order = {"agent_id": "wirt", "node": "host-1", "storage": "nfs", "recovery_switch": "LAN", "cpus": 2, "memory_mib": 4096}
    for bad in ({"node": ""}, {"node": "host-2"}, {"node": "host-3"}, {"storage": "x"}, {"recovery_switch": "x"}, {"memory_mib": 16384}):
        refused(400, s, "POST", url, {**order, **bad})
    s.call("POST", url, order)
    params = wirt.job("restore_vm")["params"]
    assert (params["node"], params["storage"]) == ("host-1", "nfs"), params
    wirt.info["vm_target"] = {"kind": "proxmox", "cluster": "labor", "cluster_id": "ab12"}
    wirt.info["vms"] = [vm]
    wirt.poll()
    p.step("Testsystem ohne Identität, Kopie mit eigener, Ersatz übernimmt nur nach Erfolg und nur einmal")


def moves(s):
    """VMs ziehen im Cluster um, bei Proxmox, Hyper-V und ESXi mit vCenter."""
    for kind, cluster in (("proxmox", {"cluster": "c1", "cluster_id": "cd34"}), ("hyperv", {"cluster": "c2"}), ("vmware", {"vcenter": "192.0.2.9"})):
        web_there = kind != "vmware"  # fremder Cluster, dieselbe Kennung
        name = lambda n: f"{kind}{n}"
        hosts = [Agent(name(i), os="linux" if web_there else "vmware", vm_target="{}") for i in range(4)]
        web, db = ({"id": f"{kind}-{n}", "name": n, "state": "Running", "disks": [{"size": GIB}]} for n in ("web", "db"))
        for i, h in enumerate(hosts):
            h.info["vm_target"] = {"kind": kind, **(cluster if i < 3 else {"cluster": "fremd"} if web_there else {})}

        def report(i, *vms):
            hosts[i].info["vms"] = list(vms)
            x = hosts[i].poll()
            assert x is None, x

        def shown(i):
            return {v["name"]: (v["gone"] > 0, v["backups"]) for v in s.get("/api/agents/" + name(i))["vms"]}

        for i, vms in enumerate([(web, db), (), (), (web,) if web_there else ()]):
            report(i, *vms)
        one_vm, all_vms = (s.call("POST", "/api/plans", {"name": f"{kind} {t}", "kind": "image", "schedule": "", "keep_last": 3, "enabled": True, "targets": t})["id"]
                           for t in ([f"vm:{name(0)}:{web['id']}"], [f"vm:{name(0)}:*", f"vm:{name(2)}:*"]))
        targets = lambda id: {t.split(":", 1)[1] for t in next(x["plan"] for x in s.get("/api/plans") if x["plan"]["id"] == id)["targets"]}
        snapshot(kind + "-s", name(0), "vm", volumes=[{"key": n, "root": f"{kind}-{n}", "fs": "hyperv", "size": GIB} for n in ("web", "db")])
        sql("INSERT INTO boot_rules(source,vm,target,storage,weekday,clock) VALUES(?,?,'x','',-1,'03:00')", name(0), web["id"])
        # Ein leerer Host wartet nur, er bekommt keinen Auftrag
        assert s.call("POST", f"/api/plans/{all_vms}/run")["queued"] == 1
        s.call("POST", f"/api/jobs/{one('SELECT MAX(id) FROM jobs')}/cancel")

        # Solange der alte Host sie noch meldet, bleibt alles
        report(1, web)
        assert targets(one_vm) == {f"{name(0)}:{web['id']}"} and shown(0) == {"web": (False, 1), "db": (False, 1)}
        report(0, db)
        assert targets(one_vm) == {f"{name(1)}:{web['id']}"}, targets(one_vm)
        assert targets(all_vms) == {name(0) + ":*", name(2) + ":*", f"{name(1)}:{web['id']}"}, targets(all_vms)
        assert shown(0) == {"db": (False, 1)} and shown(1) == {"web": (False, 1)}, (shown(0), shown(1))
        assert s.get(f"/api/agents/{name(1)}/vms/{web['id']}")["backups"][0]["snapshot_id"] == kind + "-s"
        assert one("SELECT source FROM boot_rules WHERE vm=?", web["id"]) == name(1)
        assert s.call("POST", f"/api/plans/{one_vm}/run")["queued"] == 1
        j = hosts[1].job("backup")
        assert j["params"]["paths"] == ["web"], j
        hosts[1].result(j["id"], False)
        # Der alte Host sucht sie noch, wenn sie schon weg ist: Dann sichert der neue
        assert s.call("POST", f"/api/plans/{one_vm}/run")["queued"] == 1
        j = hosts[1].job("backup")
        hosts[1].result(j["id"], False, missing=["web"])
        report(2, web)
        assert targets(one_vm) == {f"{name(1)}:{web['id']}"}, targets(one_vm)
        report(1)
        new = hosts[2].job("backup")
        assert targets(one_vm) == {f"{name(2)}:{web['id']}"} and new["params"]["paths"] == new["params"]["only"] == ["web"], new
        assert f"Auftrag {new['id']} sichert" in s.get(f"/api/jobs/{j['id']}")["log"]
        hosts[2].result(new["id"], False)
        hosts[2].info["vms"] = []
        report(1, web)
        report(2)
        # Host 0 fällt aus, Host 2 übernimmt. Dort gelten schon alle VMs
        sql("UPDATE agents SET last_seen=last_seen-600 WHERE id=?", name(0))
        sql("UPDATE vms SET seen=seen-600 WHERE agent_id=?", name(0))
        report(2, db)
        assert name(2) + ":" + db["id"] not in targets(all_vms) and shown(2) == {"db": (False, 1)} and shown(0) == {}, shown(2)
        # Zurück: kein doppelter Eintrag neben „Alle VMs“
        report(1)
        report(0, web, db)
        report(2)
        assert targets(all_vms) == {name(0) + ":*", name(2) + ":*"} and targets(one_vm) == {f"{name(0)}:{web['id']}"}, targets(all_vms)
        assert shown(0) == {"web": (False, 1), "db": (False, 1)} and shown(3) == ({"web": (False, 0)} if web_there else {}), shown(3)
        # Wirklich gelöscht, gibt es sie nur noch in den Backups
        report(0, db)
        assert shown(0)["web"] == (True, 1) and targets(one_vm) == {f"{name(0)}:{web['id']}"}
        if not web_there:
            # Ohne vCenter: Ein Ausfall sagt nichts, es könnte eine Kopie sein. Erst wenn sie weg ist, ist sie umgezogen
            sql("UPDATE agents SET last_seen=last_seen-600 WHERE id=?", name(0))
            sql("UPDATE vms SET seen=seen-600 WHERE agent_id=?", name(0))
            report(3, db)
            assert shown(0)["db"] == (False, 1) and shown(3) == {"db": (False, 0)}, shown(3)
            report(0)
            report(3, db, web)
            assert shown(0) == {} and shown(3) == {"db": (False, 1), "web": (False, 1)} and targets(one_vm) == {f"{name(3)}:{web['id']}"}, shown(3)
        for id in (one_vm, all_vms):
            s.call("DELETE", f"/api/plans/{id}")
    p.step("VMs ziehen im Cluster um, auch bei Ausfall eines Hosts: Auftrag, Starttest und Backups gehen mit")


def rescue_medium(s):
    refused(400, s, "POST", "/api/snapshots/img/restore-image", {"agent_id": "pve", "mode": "live"})
    r = s.call("POST", "/api/snapshots/img/restore-image", {"mode": "media"})
    assert s.get(f"/api/jobs/{r['job_id']}")["status"] == "waiting"
    nobody = Agent.__new__(Agent)
    nobody.auth = "-"
    assert nobody.call("POST", "/api/rescue/code", {"code": "FALSCH00"})[0] == 403
    first = nobody.call("POST", "/api/rescue/code", {"code": r["code"].lower()})[1]
    second = nobody.call("POST", "/api/rescue/code", {"code": r["code"]})[1]
    assert second["job_id"] == r["job_id"] and second["snapshot"]["id"] == "img"
    old, medium = Agent.__new__(Agent), Agent.__new__(Agent)
    old.auth, medium.auth = "restore:" + first["token"], "restore:" + second["token"]
    assert old.call("GET", "/api/rescue/info")[0] != 200 and medium.call("GET", "/api/rescue/info")[0] == 200
    medium.call("POST", f"/api/agent/jobs/{r['job_id']}/progress", {"percent": 10})
    assert s.get(f"/api/jobs/{r['job_id']}")["status"] == "running"
    medium.result(r["job_id"])
    job(s, "success", r["job_id"])
    assert nobody.call("POST", "/api/rescue/code", {"code": r["code"]})[0] == 403, "Code gilt nach dem Ende"
    live = s.call("POST", "/api/snapshots/img/restore-image", {"mode": "live"})["job_id"]
    s.call("POST", f"/api/jobs/{live}/cancel")
    x = nobody.call("POST", "/api/rescue/login", {"name": "admin", "password": "falsch"})
    assert x[0] == 401, x
    p.step("Ganzes System über Rettungsmedium: Code, neuer Start löst den alten ab, Ende sperrt beide")


def boot_tests(s):
    snapshot("alt", "gast", "vm", 10, volumes=[{"key": "alt", "root": "id1", "fs": "hyperv"}])
    snapshot("neu", "gast", "vm", 20, volumes=[{"key": "umbenannt", "root": "id1", "fs": "hyperv", "size": 5 * GIB, "snapshot": "hyperv-app"}])
    Agent("gast")
    sql("INSERT INTO vms(agent_id,id,name,data,seen) VALUES('gast','id1','umbenannt','{\"id\":\"id1\",\"name\":\"umbenannt\"}',?)", int(time.time()))
    pve = Agent("test", "linux", vm_target=json.dumps(PROXMOX))
    rule = {"source": "gast", "vm": "id1", "target": "test", "storage": "thin", "day": -1, "clock": "5:30", "network": "vmbr0", "vmid": 100, "start": True}
    for bad in ({**rule, "clock": "25:00"}, {**rule, "day": 7}, {**rule, "storage": "x"}, {**rule, "target": "gast"}, {**rule, "vm": "id2"}):
        refused(400, s, "PUT", "/api/boot-tests", bad)
    s.call("PUT", "/api/boot-tests", rule)
    r = s.get("/api/boot-tests?source=gast&vm=id1")
    assert r["rule"]["clock"] == "05:30" and r["rule"]["storage"] == "thin" and not r["recent"], r
    id = s.call("POST", "/api/boot-tests", rule)["job_id"]
    refused(409, s, "POST", "/api/boot-tests", rule)
    x = pve.job("test_vm")["params"]
    assert x["snapshot_id"] == "neu" and x["volume"] == "umbenannt" and not x.get("network") and not x.get("vmid") and not x.get("start"), x
    pve.result(id)
    page = s.get("/api/agents/gast/vms/id1")
    assert all("new_bytes" in b for b in page["backups"]), page["backups"]
    assert [b["snapshot_id"] for b in page["backups"]] == ["neu", "alt"] and page["backups"][0]["consistency"] == "app" and page["host"]["online"], page
    refused(404, s, "GET", "/api/agents/gast/vms/id2")

    # Beschädigte Sicherung: gar nicht erst, und auch nicht mehr nach dem Einreihen
    id = s.call("POST", "/api/boot-tests", rule)["job_id"]
    sql("UPDATE snapshots SET damaged=1 WHERE id='neu'")
    assert pve.poll() is None
    assert "nicht mehr verfügbar" in job(s, "failed", id)["message"]
    refused(409, s, "POST", "/api/boot-tests", rule)
    sql("UPDATE snapshots SET damaged=0 WHERE id='neu'")

    whole = {"source": "quelle", "vm": "@image", "target": "hv", "recovery_switch": "netz", "day": -1, "clock": "06:30"}
    refused(400, s, "PUT", "/api/boot-tests", {**whole, "recovery_switch": "x"})
    s.call("PUT", "/api/boot-tests", whole)
    listed = {(t["source"], t["vm"]): t for t in s.get("/api/boot-tests/list")["tests"]}
    assert listed["gast", "id1"]["last"]["status"] == "failed" and listed["quelle", "@image"]["rule"], listed
    assert s.get("/api/agents/quelle")["test_scopes"] == {"@image": True, "@check-image": True}
    s.call("DELETE", "/api/boot-tests", whole)
    # Läuft in der nächsten Minute von selbst, auf das Ergebnis wartet das Ende
    s.call("PUT", "/api/boot-tests", {**rule, "clock": time.strftime("%H:%M", time.localtime(time.time() + 60))})
    p.step("Starttests: neueste heile Sicherung, ohne Netz, nicht doppelt, Übersicht und Seite der VM")


def imports(s):
    acr = Agent("acr")
    Agent("lin", "linux")
    for bad in ({"agent_id": "acr", "files": [r"D:\pc1.tibx"]}, {"agent_id": "lin", "files": ["/x/pc1.vhdx"]}, {"agent_id": "acr", "archive": r"\\nas\PC1.zip"},
                {"agent_id": "acr"}, {"agent_id": "acr", "files": [r"D:\a.vhdx"], "archive": r"D:\a.tibx"},
                {"agent_id": "acr", "files": [r"D:\a.vhdx"], "then_vm": {"agent_id": "acr", "name": "x"}}):
        refused(400, s, "POST", "/api/import", bad)
    vm = {"agent_id": "pve", "name": "pc1-vm", "recovery_switch": "vmbr0", "cpus": 2, "memory_mib": 4096, "storage": "thin", "start": True}
    r = s.call("POST", "/api/import", {"agent_id": "acr", "files": [r' "D:\acronis\PC1 Disk 1.vhdx" '], "time": 1764540900, "then_vm": vm})
    x = acr.job("import_image")["params"]
    assert x["files"] == [r"D:\acronis\PC1 Disk 1.vhdx"] and x["target_agent"] == r["target"], x
    snap = {"id": "20261215T200000-abcdef", "agent_id": "acr", "hostname": "PC1", "os": "windows", "os_version": "Windows 11", "kind": "files", "plan_id": 5,
            "time": "2026-12-15T20:00:00Z", **IMAGE}
    code, text = acr.call("POST", "/api/agent/snapshots", snap)
    assert code < 300, text
    acr.result(r["job_id"])
    row = sql("SELECT agent_id,kind,time,plan_id,json_extract(data,'$.imported') FROM snapshots WHERE id=?", snap["id"])[0]
    assert row == (r["target"], "image", 1764540900, 0, "Acronis"), row
    assert sql("SELECT hostname,os_version FROM agents WHERE id=?", r["target"])[0] == ("PC1", "Windows 11")
    j = job(s, "success", r["job_id"])
    assert "Neue VM pc1-vm wird angelegt" in j["log"], j
    x = Agent.__new__(Agent)
    x.auth, x.info = "agent:pve:geheim", {"hostname": "PVE", "os": "linux", "arch": "amd64", "version": "9.9.9", "machine_id": "pve" * 4, "vm_target": PROXMOX}
    made = x.job("restore_vm")["params"]
    assert made["snapshot_id"] == snap["id"] and made["name"] == "pc1-vm" and made["start"], made

    # Quelle mit Zugangsdaten
    refused(400, s, "POST", "/api/acronis", {"path": r"\\nas\acronis", "agent_id": "lin"})
    refused(400, s, "POST", "/api/acronis", {"path": "acronis", "agent_id": "acr"})
    refused(400, s, "POST", "/api/acronis", {"path": r"\\nas\acronis", "agent_id": "acr", "password": "a,b"})
    source = {"name": "NAS", "path": "\\\\nas\\acronis\\", "agent_id": "acr", "username": r"NAS\backup", "password": "geheim1", "archive_password": "geheim2"}
    q = s.call("POST", "/api/acronis", source)
    refused(409, s, "POST", f"/api/acronis/{q['id']}/scan")
    x = acr.job("acronis_scan")["params"]
    assert (x["path"], x["share_user"], x["share_password"], x["archive_password"]) == (r"\\nas\acronis", r"NAS\backup", "geheim1", "geheim2"), x
    archive = r"\\nas\acronis\PC2\PC2.tibx"
    catalog = {"path": r"\\nas\acronis", "archives": [{"path": archive, "folder": "PC2", "name": "PC2", "backups": [{"id": "B1", "time": 100}, {"id": "B2", "time": 200}]}]}
    acr.result(q["job_id"], catalog=catalog)
    listed = s.get("/api/acronis")
    assert listed["sources"][0]["catalog"]["archives"][0]["path"] == archive and listed["sources"][0]["has_password"], listed
    refused(400, s, "POST", "/api/import", {"source_id": q["id"], "archive": r"\\andere\PC2.tibx", "backup_id": "B1"})
    first = s.call("POST", "/api/import", {"source_id": q["id"], "archive": archive, "backup_id": "B1"})
    second = s.call("POST", "/api/import", {"source_id": q["id"], "archive": archive, "backup_id": "B2"})
    assert first["target"] == second["target"], "zwei Sicherungen eines Archivs, zwei Maschinen"
    refused(409, s, "POST", "/api/import", {"source_id": q["id"], "archive": archive, "backup_id": "B1"})
    x = acr.job("import_image")
    assert x["id"] == first["job_id"] and x["params"]["share_password"] == "geheim1" and x["params"]["backup_id"] == "B1", x
    acr.result(first["job_id"], False)
    # Dieselbe Maschine unter einem neuen Pfad kommt zum früheren Eintrag
    s.call("POST", f"/api/jobs/{second['job_id']}/cancel")
    moved = s.call("POST", "/api/import", {"agent_id": "acr", "archive": r"\\nas\neu\PC1.tibx", "share_user": "NAS", "share_password": "geheim3"})
    assert acr.job("import_image")["params"]["share_password"] == "geheim3"
    acr.call("POST", "/api/agent/snapshots", {**snap, "id": "20261216T200000-abcdef", "hostname": "pc1", "time": "2026-12-16T20:00:00Z"})
    acr.result(moved["job_id"])
    row = sql("SELECT agent_id,time FROM snapshots WHERE id='20261216T200000-abcdef'")[0]
    assert row == (r["target"], 1797451200), row
    assert not sql("SELECT 1 FROM agents WHERE id=?", moved["target"]), "leerer Eintrag blieb"
    assert not sql("SELECT 1 FROM jobs WHERE params LIKE '%geheim%' OR log LIKE '%geheim%'"), "Passwort in einem Auftrag gespeichert"
    s.call("PUT", f"/api/acronis/{q['id']}", {**source, "password": "", "archive_password": ""})
    assert s.get("/api/acronis")["sources"][0]["has_password"], "Passwort ging beim Ändern verloren"
    s.call("DELETE", f"/api/acronis/{q['id']}")
    p.step("Import: Zeit und Maschine aus dem Auftrag, danach neue VM, Passwörter nur beim Agent")


def vmware(s):
    proxy = Agent("prx")
    host = {"name": "esx1", "host": "192.0.2.60", "user": "root", "password": "geheim4", "proxy": "prx"}
    for bad in ({**host, "proxy": "nix"}, {**host, "password": ""}, {**host, "user": ""}, {**host, "host": "a b"}):
        refused(400, s, "POST", "/api/vmware", bad)
    r = s.call("POST", "/api/vmware", host)
    refused(400, s, "POST", "/api/vmware", {**host, "name": "anders"})
    x = proxy.job("vmware_attach")
    assert "password" not in x["params"] and "user" not in x["params"], x
    proxy.result(x["id"], vmware={"thumbprint": "AB:12"})
    notice = next(n for n in s.get("/api/identity-notices") if n["kind"] == "vmware_cert")
    assert "ab12" in json.dumps(notice), notice
    refused(409, s, "POST", f"/api/vmware/{r['id']}/confirm", {"thumbprint": "ff"})
    s.call("POST", f"/api/vmware/{r['id']}/confirm", {"thumbprint": "ab12"})
    x = proxy.job("vmware_attach")
    q = x["params"]
    assert (q["password"], q["user"], q["thumbprint"], q["name"]) == ("geheim4", "root", "ab12", "esx1") and len(q["secret"]) > 20, q
    assert not sql("SELECT 1 FROM jobs WHERE params LIKE '%geheim%' OR params LIKE ?", f"%{q['secret']}%")
    proxy.result(x["id"], vmware={"about": "VMware ESXi", "thumbprint": "ab12"})
    esx = Agent.__new__(Agent)
    esx.auth, esx.info = f"agent:{r['id']}:{q['secret']}", {"hostname": "esx1", "os": "vmware", "version": "9.9.9"}
    assert esx.poll(unreachable=True) is None and not s.get("/api/vmware")[0]["online"], "der Proxy fragt, der Host ist aus"
    assert esx.poll() is None
    row = s.get("/api/vmware")[0]
    assert row["about"] == "VMware ESXi" and row["online"] and row["proxy_host"] == "PRX" and row["attach_status"] == "success", row
    s.call("PUT", f"/api/vmware/{r['id']}", {**host, "host": "esx1.firma.example", "password": ""})
    assert "password" not in proxy.job("vmware_attach")["params"], "neue Adresse ohne Bestätigung"
    assert s.call("POST", f"/api/agents/{r['id']}/uninstall") == {"job_id": 0}
    assert proxy.job("vmware_detach")["params"]["agent_id"] == r["id"] and esx.poll() == 401
    p.step("VMware-Host: erst Zertifikat bestätigen, dann Zugangsdaten, Entfernen räumt beim Agent auf")

    if go_server:
        return  # der Go-Server braucht immer einen Agent
    # Ohne Proxy verbindet sich der Server selbst. Diesen Host gibt es nicht
    r = s.call("POST", "/api/vmware", {**host, "host": "127.0.0.1:9", "proxy": ""})
    j = job(s, "failed", r["job_id"])
    row = s.get("/api/vmware")[0]
    assert "nicht erreichbar" in j["message"] and row["proxy_host"] == "Bastion-Server" and row["proxy_online"] and not row["online"], (j, row)
    s.call("POST", f"/api/agents/{r['id']}/uninstall")
    assert not s.get("/api/vmware")

    # Als Ziel braucht er Speicher und Netz, das VLAN steckt in der Portgruppe
    esx = Agent("esx2", os="vmware", vm_target=json.dumps({"kind": "vmware", "image_vm": True, "storages": [{"name": "ds1"}], "bridges": ["VM Network"]}))
    order = {"agent_id": "esx2", "name": "neu", "storage": "ds1", "recovery_switch": "VM Network", "cpus": 2, "memory_mib": 4096}
    for bad in ({"storage": "x"}, {"recovery_switch": "x"}, {"recovery_vlan": 5}):
        refused(400, s, "POST", "/api/snapshots/img/restore-vm", {**order, **bad})
    k = s.call("POST", "/api/snapshots/img/restore-vm", order)["job_id"]
    x = esx.job("restore_vm")
    assert x["params"]["storage"] == "ds1" and "vmid" not in x["params"], x
    s.call("POST", f"/api/jobs/{k}/cancel")
    esx.result(k, success=False)
    p.step("VMware-Host ohne Agent: der Server verbindet sich selbst, neue VMs brauchen Speicher und Netz")


def upload(s, body, want=200):
    req = urllib.request.Request(p.BASE + "/api/rescue/upload", method="POST", data=body, headers={"X-Bastion": "1"})
    try:
        with s.web.open(req, timeout=60) as r:
            assert want == 200, "Upload angenommen"
            return json.load(r)["ok"]
    except urllib.error.HTTPError as e:
        text = e.read().decode()
        assert e.code == want, (e.code, text)
        return text


def rescue_system(s):
    status = s.get("/api/rescue-status")
    assert not status["winpe"] and status["pxe"] == {"on": True, "ip": "192.0.2.10", "errors": []}, status
    refused(400, s, "GET", "/api/rescue/kit/winpe")  # noch kein Agent bereitgestellt
    refused(400, s, "GET", "/api/rescue/kit/linux")  # liegt dem Server bei
    for platform, name in (("linux-amd64", "bastion-agent"), ("windows-amd64", "bastion-agent.exe")):
        folder = f"{p.DATA}/agents/{platform}"
        os.makedirs(folder, exist_ok=True)
        for n, text in ((name, "Programm"), ("VERSION", "9.9.9")):
            with open(f"{folder}/{n}", "w") as f:
                f.write(text)
    z = zipfile.ZipFile(io.BytesIO(s.call("GET", "/api/rescue/kit/winpe", raw=True)))
    text = z.read("bastion-rescue-kit-winpe/bauen.ps1")
    assert text.startswith(b"\xef\xbb\xbf") and b"\r\n" in text and status["fingerprint"].encode() in text

    big = b"\0" * (1 << 20)
    iso = big[:0x8001] + b"CD001" + big
    note = {"kind": "winpe", "server": p.BASE, "fingerprint": status["fingerprint"], "agent": "9.9.9", "built": "2026-12-20T10:00:00Z"}

    def packed(files, note=note):
        out = io.BytesIO()
        with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("x/bastion-rescue.json", json.dumps(note))
            for n, b in files.items():
                z.writestr("x/" + n, b)
        return out.getvalue()

    wim, sdi = b"MSWIM\0\0\0" + big, b"$SDI" + big
    good = {"winpe.wim": wim, "winpe-boot.sdi": sdi, "bastion-rescue-winpe.iso": iso, "../../fremd": b"x"}
    assert "Build-Paket" in upload(s, b"kein Archiv", 400)
    assert "anderen Bastion-Server" in upload(s, packed(good, {**note, "fingerprint": "00"}), 400)
    assert "liegt dem Server bei" in upload(s, packed(good, {**note, "kind": "linux"}), 400)
    assert "bastion-rescue-winpe.iso fehlt" in upload(s, packed({"winpe.wim": wim}), 400)
    assert "Format" in upload(s, packed({**good, "winpe.wim": iso}), 400)
    assert "unvollständig" in upload(s, packed({**good, "winpe.wim": wim[:1000]}), 400)
    assert not s.get("/api/rescue-status")["winpe"], "abgelehnter Upload wurde übernommen"
    assert "bereitgestellt" in upload(s, packed(good))
    assert s.call("GET", "/api/rescue/file/bastion-rescue-winpe.iso", raw=True) == iso
    part = s.call("GET", "/api/rescue/file/bastion-rescue-winpe.iso", raw=True, head={"Range": "bytes=32769-"})
    assert part == iso[32769:], "Fortsetzen ab einer Stelle"
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as t:
        for n, b in {"bastion-rescue.json": json.dumps({**note, "server": "https://alt.firma.example"}).encode(), "winpe.wim": wim, "bastion-rescue-winpe.iso": iso}.items():
            h = tarfile.TarInfo("y/" + n)
            h.size = len(b)
            t.addfile(h, io.BytesIO(b))
    text = upload(s, out.getvalue())
    assert "Achtung" in text and "winpe-boot.sdi entfernt" in text, text
    status = s.get("/api/rescue-status")
    assert status["winpe"] and status["built"]["agent"] == "9.9.9", status
    refused(404, s, "GET", "/api/rescue/file/winpe.wim")
    assert not os.listdir(p.DATA + "/cache") or not [x for x in os.listdir(p.DATA + "/cache") if x.startswith("rescue")]
    p.step("Rettungssystem: Paket zum Bauen, Prüfung beim Hochladen, Download")

    # Das Medium im Server-Paket: Beim Herunterladen kommen Adresse und Fingerabdruck hinein
    assert status["linux"] and status["linux_iso"] and status["linux_built"] == {"time": 1798000000, "agent": "9.9.9"}, status
    assert status["linux_server"] == p.BASE, status
    whole = s.call("GET", "/api/rescue/file/bastion-rescue-linux.iso", raw=True)
    with s.web.open(p.BASE + "/api/rescue/file/bastion-rescue-linux.iso", timeout=60) as r:
        assert "bastion-rescue-linux-9.9.9.iso" in r.headers["Content-Disposition"], r.headers["Content-Disposition"]
    menu = whole[5000:5400].decode()
    assert menu.rstrip() == f"linux /boot/vmlinuz quiet bastion.server={p.BASE} bastion.fp={status['fingerprint']}", menu
    assert whole[:5000] + whole[5400:] == MEDIUM[:5000] + MEDIUM[5400:], "Rest der ISO verändert"
    for at in (1, 5000, 5123, 5400, 9000):
        part = s.call("GET", "/api/rescue/file/bastion-rescue-linux.iso", raw=True, head={"Range": f"bytes={at}-"})
        assert part == whole[at:], f"Fortsetzen ab {at}"
    # Denselben Inhalt holen Agents, für neue VMs und für den eigenen Neustart
    head = {"Authorization": "Bearer " + Agent("holt", os="linux").auth}
    for name, want in (("bastion-rescue-linux.iso", whole), ("linux-vmlinuz", whole[6000:9000]), ("linux-initrd.img", whole[10_000:25_000])):
        got = p.Server().call("GET", "/api/agent/download/rescue/" + name, raw=True, head=head)
        assert got == want, name
    p.step("Rettungssystem im Server-Paket: Adresse und Fingerabdruck eingetragen, sonst unverändert")


MEDIUM = os.urandom(5000) + b"linux /boot/vmlinuz quiet @BASTION@".ljust(400) + os.urandom(20_000)


LOADERS = {name: os.urandom(200_000) for name in ("shimx64.efi", "grubx64.efi", "undionly.kpxe")}


def supplied_medium(folder):
    os.makedirs(folder)
    with open(folder + "/bastion-rescue-linux.iso", "wb") as f:
        f.write(MEDIUM)
    with open(folder + "/medium.json", "w") as f:
        json.dump({"agent": "9.9.9", "built": 1798000000, "config": [5000, 400], "kernel": [6000, 3000], "initrd": [10_000, 15_000]}, f)
    os.makedirs(folder + "/pxe")
    for name in LOADERS:
        with open(f"{folder}/pxe/{name}", "wb") as f:
            f.write(LOADERS[name])


def network_boot(s):
    loader = LOADERS["shimx64.efi"]
    menu = urllib.request.urlopen("http://192.0.2.10:8080/pxe/boot.ipxe").read().decode()
    assert menu.startswith("#!ipxe\nkernel ") and f"bastion.server={p.BASE} bastion.fp=" in menu, menu
    assert urllib.request.urlopen("http://192.0.2.10:8080/pxe/shimx64.efi").read() == loader
    for name, at, size in (("linux-vmlinuz", 6000, 3000), ("linux-initrd.img", 10_000, 15_000)):
        assert urllib.request.urlopen("http://192.0.2.10:8080/pxe/" + name).read() == MEDIUM[at:at + size], name
    with socket.create_connection(("192.0.2.10", 8080), 5) as c:
        c.sendall(b"GET /pxe/linux-vmlinuz HTTP/1.1\r\nHost: x\r\nRange: bytes=1000-2999\r\nConnection: close\r\n\r\n")
        with c.makefile("rb") as f:
            head, body = f.read().split(b"\r\n\r\n", 1)
    assert b"\r\nContent-Length: 2000" in head and body == MEDIUM[7000:9000], head
    for name in ("initial-admin-password.txt", "..%2Fbastion.db", "medium.json"):
        try:
            urllib.request.urlopen("http://192.0.2.10:8080/pxe/" + name)
            raise SystemExit("FEHLER: ausgeliefert: " + name)
        except urllib.error.HTTPError as e:
            assert e.code == 404
    u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    u.settimeout(5)
    u.sendto(b"\0\x01/grub/grub.cfg\0octet\0", ("192.0.2.10", 69))
    answer, peer = u.recvfrom(2000)
    u.sendto(b"\0\x04\0\x01", peer)
    assert answer[4:].startswith(b"set timeout=0\n") and f"bastion.server={p.BASE} ".encode() in answer, answer
    answer = b""
    u.sendto(b"\0\x01shimx64.efi\0octet\0blksize\x001468\0tsize\x000\0", ("192.0.2.10", 69))
    got, answer, size, block = b"", b"", 0, 0
    while not answer or answer[1] == 6 or size == block:
        answer, peer = u.recvfrom(2000)
        size = len(answer) - 4
        if answer[1] == 6:
            assert b"tsize\0" + str(len(loader)).encode() in answer, answer
            block = int(answer[2:].split(b"\0")[1])
            u.sendto(b"\0\x04\0\0", peer)
        else:
            got += answer[4:]
            u.sendto(b"\0\x04" + answer[2:4], peer)
    assert got == loader, "TFTP liefert etwas anderes"
    u.sendto(b"\0\x01../bastion.db\0octet\0", ("192.0.2.10", 69))
    assert u.recvfrom(600)[0][1] == 5, "TFTP gibt fremde Dateien heraus"
    ask = bytearray(240)
    ask[0:3], ask[236:240] = b"\x01\x01\x06", b"\x63\x82\x53\x63"
    ask += b"\x35\x01\x03\x3c\x09PXEClient\x5d\x02\0\x07\xff"
    u.sendto(ask, ("192.0.2.10", 4011))
    answer = u.recv(2000)
    assert answer[0] == 2 and answer[108:].startswith(b"shimx64.efi\0") and answer[20:24] == bytes([192, 0, 2, 10]), answer
    # Ohne Proxy-DHCP und zurück, jeweils sofort. Ein belegter Port wird gemeldet
    s.call("PUT", "/api/settings", {"pxe_dhcp": "0"})
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as other:
        other.bind(("192.0.2.10", 67))
        s.call("PUT", "/api/settings", {"pxe_dhcp": "1"})
        errors = s.get("/api/rescue-status")["pxe"]["errors"]
        assert len(errors) == 1 and errors[0].startswith("Proxy-DHCP auf Port 67: "), errors
    s.call("PUT", "/api/settings", {"pxe_dhcp": "1"})
    assert s.get("/api/rescue-status")["pxe"]["errors"] == []
    u.sendto(ask, ("192.0.2.10", 4011))
    assert u.recv(2000)[0] == 2
    p.step("Netzwerkstart: Proxy-DHCP, TFTP und Menü, sonst wird nichts herausgegeben. Einstellungen gelten sofort")


# Hängt vom Zeitpunkt der Abfrage oder vom Programm ab
CHANGING = {"online", "agent_online", "proxy_online", "version", "server_version", "uptime", "free", "time_now", "now"}
PAGES = ["vm-targets", "snapshots", "snapshots/img", "snapshots/neu", "agents", "agents/gast", "agents/quelle", "agents/pve", "agents/gast/vms/id1",
         "boot-tests?source=gast&vm=id1", "boot-tests/list", "acronis", "vmware", "restores", "identity-notices", "jobs?limit=300"]


def difference(a, b, where):
    if not b and (not a or ".agent." in where):
        return  # Go lässt leere Felder weg und füllt auf der Seite eines Rechners nicht alle
    if isinstance(a, dict) and isinstance(b, dict):
        for k in (a.keys() | b.keys()) - CHANGING:
            yield from difference(a.get(k), b.get(k), f"{where}.{k}")
    elif isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        for i, (x, y) in enumerate(zip(a, b)):
            yield from difference(x, y, f"{where}[{i}]")
    elif a != b:
        yield f"{where}: {str(a)[:150]} statt {str(b)[:150]}"


def answers(s):
    out = {}
    for page in PAGES:
        try:
            with s.web.open(p.BASE + "/api/" + page, timeout=30) as r:
                out[page] = json.load(r)
        except urllib.error.HTTPError as e:
            out[page] = e.code
    return out


def main():
    # Die Skripte des Rettungssystems liegen neben dem Programm
    os.makedirs(root + "/programm")
    program = shutil.copy(server, root + "/programm/server")
    supplied_medium(root + "/programm/rescue/linux")
    os.symlink(os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "rescue/winpe"), root + "/programm/rescue/winpe")
    srv = start_server(program, "-pxe")
    password = p.first_password()
    s = p.setup(password)
    p.step("Server gestartet")
    for part in (stalled, new_vms, identities, moves, rescue_medium, boot_tests, imports, vmware, rescue_system, network_boot):
        part(s)
    planned = p.until("geplanter Starttest", lambda: one("SELECT id FROM jobs WHERE type='test_vm' AND created_by='Zeitplan'"), 130)
    check_stalled()
    p.step(f"Der Zeitplan hat den Starttest eingereiht (Auftrag {planned}) und hängende Aufträge beendet")
    # ohne Zeitplan ändert sich zwischen den Abfragen nichts mehr
    sql("DELETE FROM boot_rules WHERE vm='id1'")
    assert stop(srv) == 0, "Server endet mit Fehler"
    srv = start_server(program, "-pxe")
    s = p.Server()
    s.login(password)
    rust = answers(s)
    stop(srv)
    if go_server:
        srv = start_server(shutil.copy(go_server, root + "/programm/go"), "-pxe")
        s = p.Server()
        s.login(password)
        go = answers(s)
        found = [x for page in PAGES for x in difference(rust[page], go[page], page)]
        assert not found, "Rust antwortet anders als Go:\n" + "\n".join(found)
        stop(srv)
        p.step(f"Beide Server antworten auf {len(PAGES)} Seiten gleich")
    p.step("Fertig, alles bestanden")


run(main)
