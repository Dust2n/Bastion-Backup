#!/usr/bin/env python3
"""Prüft einen echten ESXi-Host: sichern, prüfen, als neue VM zurückspielen.

  rust/esxtest.py ORDNER SERVER AGENT HOST BENUTZER PASSWORTDATEI [--proxy] [--start] VM[=SHA256]...

Der Server verbindet sich selbst mit dem Host, mit --proxy tut es der Agent.
Jede VM wird zweimal gesichert, ihre Platten landen in ORDNER/platten. Mit
SHA256 muss die erste Platte genau diesen Inhalt haben. Danach entsteht aus
der Sicherung eine neue VM auf dem Host. Ihre eigene Sicherung muss dieselben
Platten ergeben, dann wird sie gelöscht. Mit --start läuft auch ein Starttest,
dafür braucht der Gast VMware Tools.
"""
import hashlib, time

from esx import Esx
from hilfen import *

port(18463)
host, user, secret = sys.argv[4:7]
password = open(secret).read().strip()
flags = {a for a in sys.argv[7:] if a.startswith("--")}
vms = dict((v.split("=") + [""])[:2] for v in sys.argv[7:] if v not in flags)


def backup(s, host_id, store, names):
    """Sichert die VMs und liefert die Sicherung."""
    plan = s.call("POST", "/api/plans", {"name": f"ESX {names[0]}", "kind": "vm", "paths": names, "schedule": "0 3 * * *", "keep_last": 9,
                                         "enabled": True, "storage_id": store, "targets": ["agent:" + host_id]})["id"]
    for n in (1, 2) if names == list(vms) else (1,):
        time.sleep(1.1)
        s.call("POST", f"/api/plans/{plan}/run")
        k = p.until("Auftrag", lambda: max((j["id"] for j in s.get("/api/jobs?limit=5") if j["status"] in ("queued", "running")), default=None), 15)
        j = job(s, "success", k, 900)
        print(j["log"] if isinstance(j["log"], str) else "\n".join(map(str, j["log"])))
        assert "-00000" not in str(j["log"]), "VM hängt noch an einer Änderungsdatei"
        p.step(f"{n}. Sicherung von {', '.join(names)}: {j['message']}")
    return max(s.get("/api/snapshots"), key=lambda x: x["time"])["id"]


def disks(s, agent, snap, name):
    """Prüfwerte der Platten einer gesicherten VM."""
    target = f"{root}/platten/{name}"
    k = s.call("POST", f"/api/snapshots/{snap}/restore", {"agent_id": agent, "volume": name, "target": target, "paths": [], "overwrite": "replace"})
    job(s, "success", k["job_id"], 600)
    out = []
    for f in sorted(os.listdir(target + "/disks")):
        with open(f"{target}/disks/{f}", "rb") as h:
            out.append(hashlib.file_digest(h, "sha256").hexdigest())
        os.remove(f"{target}/disks/{f}")
    return out


def main():
    esx = Esx(host, user, password)
    before = esx.vms()
    start_server()
    s = p.setup(p.first_password())
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    agent = start_agent()
    own = s.agent()["id"]
    proxy = own if "--proxy" in flags else ""
    r = s.call("POST", "/api/vmware", {"name": "ESX", "host": host, "user": user, "password": password, "proxy": proxy})
    id = r["id"]
    job(s, "success", r["job_id"])
    seen = next(x for x in s.get("/api/identity-notices") if x["kind"] == "vmware_cert")["thumbprint"]
    j = job(s, "success", s.call("POST", f"/api/vmware/{id}/confirm", {"thumbprint": seen})["job_id"])
    p.step(f"Zertifikat bestätigt, {j['message']}")
    found = p.until("VMs", lambda: s.get(f"/api/agents/{id}").get("vms"), 60)
    assert set(vms) <= {v["name"] for v in found}, found
    # Kennt den Host auch nach einem Neustart
    stop(agent)
    if not proxy:
        stop(running[0])
        start_server()
        time.sleep(3)
    start_agent()
    p.step("VMs gemeldet: " + ", ".join(f"{v['name']} ({v['state']})" for v in found))

    snap = backup(s, id, store, list(vms))
    target = p.until("Ziel", lambda: next((t for t in s.get("/api/vm-targets") if t["agent_id"] == id and t["online"]), None), 60)["target"]
    assert target["kind"] == "vmware" and target["bridges"], target
    space = max(target["storages"], key=lambda x: (x["type"] == "VMFS", x["free"]))["name"]
    for name, want in vms.items():
        old = disks(s, own, snap, name)
        assert want in ("", old[0]), f"{name}: {old[0]} statt {want}"
        p.step(f"{name}: {len(old)} Platte(n) zurück{', Inhalt stimmt' if want else ''}")
        new = f"bastion-test-{name}"
        order = {"agent_id": id, "volume": name, "name": new, "storage": space, "restore_mode": "new"}
        j = job(s, "success", s.call("POST", f"/api/snapshots/{snap}/restore-vm", order)["job_id"], 900)
        print(j["log"])
        p.step(f"{name} als neue VM: {j['message']}")
        assert new in esx.vms()
        p.until(new, lambda: new in [v["name"] for v in s.get(f"/api/agents/{id}")["vms"]], 400)
        again = disks(s, own, backup(s, id, store, [new]), new)
        assert again == old, f"{new}: {again} statt {old}"
        esx.destroy(new)
        p.step(f"{new}: Platten sind gleich, VM wieder gelöscht")
        if "--start" in flags:
            order = {"source": id, "vm": next(v["id"] for v in found if v["name"] == name), "target": id, "storage": space}
            j = job(s, "success", s.call("POST", "/api/boot-tests", order)["job_id"], 1200)
            print(j["log"])
            p.step(f"Starttest: {j['message']}")
    assert esx.vms() == before, "auf dem Host ist etwas zurückgeblieben"
    s.call("POST", f"/api/agents/{id}/uninstall")
    if proxy:
        p.until("Host abgemeldet", lambda: '"remotes"' not in open(f"{root}/agent/agent.json").read(), 60)
    assert not [t for t in s.get("/api/vm-targets") if t["agent_id"] == id]
    p.step("Host wieder entfernt. Fertig, alles bestanden")


run(main)
