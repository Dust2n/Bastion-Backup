#!/usr/bin/env python3
"""Prüft den Agent als Stellvertreter für einen echten ESXi-Host.

  rust/esxtest.py ORDNER SERVER AGENT HOST BENUTZER PASSWORTDATEI VM[=SHA256]...

Sichert die VMs zweimal und legt ihre Platten in ORDNER/platten ab. Mit
SHA256 muss die erste Platte genau diesen Inhalt haben.
"""
import hashlib, time

from hilfen import *

port(18463)
host, user, secret = sys.argv[4:7]
vms = dict((v.split("=") + [""])[:2] for v in sys.argv[7:])


def main():
    start_server()
    s = p.setup(p.first_password())
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    agent = start_agent()
    proxy = s.agent()["id"]
    r = s.call("POST", "/api/vmware", {"name": "ESX", "host": host, "user": user, "password": open(secret).read().strip(), "proxy": proxy})
    id = r["id"]
    job(s, "success", r["job_id"])
    seen = next(x for x in s.get("/api/identity-notices") if x["kind"] == "vmware_cert")["thumbprint"]
    j = job(s, "success", s.call("POST", f"/api/vmware/{id}/confirm", {"thumbprint": seen})["job_id"])
    p.step(f"Zertifikat bestätigt, {j['message']}")
    found = p.until("VMs", lambda: s.get(f"/api/agents/{id}").get("vms"), 60)
    assert set(vms) <= {v["name"] for v in found}, found
    stop(agent)
    agent = start_agent()  # kennt den Host auch nach einem Neustart
    p.step("VMs gemeldet: " + ", ".join(f"{v['name']} ({v['state']})" for v in found))

    plan = s.call("POST", "/api/plans", {"name": "ESX", "kind": "vm", "paths": list(vms), "schedule": "0 3 * * *", "keep_last": 9,
                                         "enabled": True, "storage_id": store, "targets": ["agent:" + id]})["id"]
    for n in (1, 2):
        time.sleep(1.1)
        s.call("POST", f"/api/plans/{plan}/run")
        k = p.until("Auftrag", lambda: max((j["id"] for j in s.get("/api/jobs?limit=5") if j["status"] in ("queued", "running")), default=None), 15)
        j = job(s, "success", k, 500)
        print(j["log"] if isinstance(j["log"], str) else "\n".join(map(str, j["log"])))
        assert "-00000" not in str(j["log"]), "VM hängt noch an einer Änderungsdatei"
        p.step(f"{n}. Sicherung: {j['message']}")
    snap = max(s.get("/api/snapshots"), key=lambda x: x["time"])
    for name, want in vms.items():
        k = s.call("POST", f"/api/snapshots/{snap['id']}/restore", {"agent_id": proxy, "volume": name, "target": f"{root}/platten/{name}", "paths": [], "overwrite": "replace"})
        j = job(s, "success", k["job_id"], 300)
        for f in sorted(os.listdir(f"{root}/platten/{name}/disks")):
            with open(f"{root}/platten/{name}/disks/{f}", "rb") as h:
                got = hashlib.file_digest(h, "sha256").hexdigest()
            assert want in ("", got), f"{name}: {got} statt {want}"
            want = ""
            p.step(f"{name}: {f} zurück{', Inhalt stimmt' if vms[name] else ''}")
    s.call("POST", f"/api/agents/{id}/uninstall")
    p.until("Host abgemeldet", lambda: '"remotes"' not in open(f"{root}/agent/agent.json").read(), 60)
    p.step("Host wieder entfernt. Fertig, alles bestanden")


run(main)
