#!/usr/bin/env python3
"""Spielt VMs und ganze Systeme quer zwischen echten Hosts zurück.

  rust/quertest.py ORDNER SERVER AGENT ADRESSE HOST... WEG...

ADRESSE  dieses Rechners, wie die Hosts ihn sehen
HOST     Art=Adresse,Benutzer,Passwortdatei[,Speicher], Art: esxi, proxmox, hyperv
WEG      Art:VM>Art>Art...  die VM vom ersten Host zum nächsten und so weiter
         Exportdatei,Rettungs-ISO,Netz>Art  ein Systemabbild als neue VM.
         Das Netz braucht DHCP und einen Weg zu ADRESSE

Alle Hosts kommen so dazu wie im Fenster „System hinzufügen“. Nach jedem
Schritt einer VM wird die neue gesichert, Platten und Netzwerkkarten müssen gleich sein. Das
Passwort der Exportdatei steht in KEY. AGENT.exe ist der Agent für Windows. Die
neuen VMs heißen bastion-test-… und bleiben stehen, damit man sie starten kann.
"""
import base64, hashlib, shutil, time

from hilfen import *

port(18466)
hosts = dict(a.split("=", 1) for a in sys.argv[5:] if ">" not in a)
ways = [a.split(">") for a in sys.argv[5:] if ">" in a]
KIND = {"esxi": "vmware"}


def connect(s, kind, line):
    """Bindet einen Host an und liefert seine Kennung."""
    address, user, secret = line.split(",")[:3]
    with open(secret) as f:
        password = f.read().strip()
    if kind == "esxi":
        r = s.call("POST", "/api/vmware", {"name": kind, "host": address, "user": user, "password": password})
        job(s, "success", r["job_id"])
        seen = next(x for x in s.get("/api/identity-notices") if x["kind"] == "vmware_cert")["thumbprint"]
        job(s, "success", s.call("POST", f"/api/vmware/{r['id']}/confirm", {"thumbprint": seen})["job_id"])
        return r["id"]
    ask = {"role": kind, "targets": [address], "user": user, "password": password}
    url = "/api/rollouts/connect"
    text = refused(400, s, "POST", url, {**ask, "password": "falsch", "unverified": True})
    assert address in text, text
    if kind == "hyperv":
        assert "Zertifikat" in refused(409, s, "POST", url, ask)
        ask["unverified"] = True
    id = s.call("POST", url, ask)["ids"][0]
    r = p.until(kind, lambda: next((r for r in s.get("/api/rollouts") if r["id"] == id and r["status"] in ("done", "failed")), None), 150)
    assert r["status"] == "done", r
    assert "schon angebunden" in refused(400, s, "POST", url, ask)
    assert s.get("/api/credentials") == [], "Zugangsdaten wurden gespeichert"
    return r["agent_id"]


def finish(s, k, limit=1500):
    """Wartet auf den Auftrag und zeigt sein Protokoll."""
    j = job(s, "success", k, limit)
    print(j["log"])
    return j


def backup(s, host, name):
    plan = s.call("POST", "/api/plans", {"name": name, "kind": "vm", "paths": [name], "schedule": "0 3 * * *", "keep_last": 9,
                                         "enabled": True, "storage_id": store, "targets": ["agent:" + host]})["id"]
    time.sleep(1.1)
    s.call("POST", f"/api/plans/{plan}/run")
    finish(s, p.until("Auftrag", lambda: max((j["id"] for j in s.get("/api/jobs?limit=5") if j["status"] in ("queued", "running")), default=None), 15))
    return max(s.get("/api/snapshots"), key=lambda x: x["time"])["id"]


def disks(s, snap, name):
    """Prüfwerte der Platten einer gesicherten VM und die Zahl ihrer Netzwerkkarten."""
    target = f"{root}/platten"
    order = {"agent_id": own, "volume": name, "target": target, "paths": [], "overwrite": "replace"}
    job(s, "success", s.call("POST", f"/api/snapshots/{snap}/restore", order)["job_id"], 600)
    with open(f"{target}/vm.json") as f:
        out = [len(json.load(f)["vm"]["nics"] or [])]
    for f in sorted(os.listdir(target + "/disks")):
        with open(f"{target}/disks/{f}", "rb") as h:
            out.append(hashlib.file_digest(h, "sha256").hexdigest())
    shutil.rmtree(target)
    return out


def order(s, id, kind, name):
    """Das Ziel einer neuen VM: der genannte Speicher oder der größte freie."""
    t = p.until("Ziel", lambda: next((t for t in s.get("/api/vm-targets") if t["agent_id"] == id and t["online"]), None), 90)["target"]
    assert t["kind"] == KIND.get(kind, kind), t
    o = {"agent_id": id, "name": name}
    if kind != "hyperv":
        o["storage"] = (hosts[kind].split(",") + [""])[3] or max(t["storages"], key=lambda x: x["free"])["name"]
    return o


def main():
    global store, own
    os.makedirs(p.DATA + "/rescue", mode=0o700)
    for name, src in (("linux-amd64/bastion-agent", go_agent), ("windows-amd64/bastion-agent.exe", go_agent + ".exe")):
        os.makedirs(f"{p.DATA}/agents/{os.path.dirname(name)}")
        shutil.copy(src, f"{p.DATA}/agents/{name}")
    start_server()
    s = p.setup(p.first_password())
    s.call("PUT", "/api/settings", {"public_url": f"https://{sys.argv[4]}:18466"})
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    start_agent()
    own = s.agent()["id"]
    ids, images = {}, {}
    for kind, line in hosts.items():
        ids[kind] = connect(s, kind, line)
        p.step(f"{kind} verbunden")

    for n, (source, *to) in enumerate(ways, 1):
        if "," in source:
            file, iso, net = source.split(",")
            link = f"{p.DATA}/rescue/bastion-rescue-{'winpe' if 'win' in os.path.basename(iso) else 'linux'}.iso"
            if not os.path.exists(link):
                os.symlink(os.path.abspath(iso), link)
            if file not in images:
                old = {x["id"] for x in s.get("/api/snapshots")}
                s.call("POST", f"/api/import-file?path={file}", None, {"X-Bastion-Passphrase": base64.b64encode(os.environ["KEY"].encode()).decode()})
                images[file] = p.until("Import", lambda: next((x for x in s.get("/api/snapshots") if x["id"] not in old), None), 600)
            snap = images[file]
            for kind in to:
                o = {**order(s, ids[kind], kind, f"bastion-test-{n}"), "restore_mode": "test", "recovery_switch": net, "cpus": 2, "memory_mib": 4096, "start": True}
                j = finish(s, s.call("POST", f"/api/snapshots/{snap['id']}/restore-vm", o)["job_id"])
                p.step(f"Systemabbild {snap['hostname']} → {kind}: {j['message']}")
            continue
        kind, name = source.split(":")
        host = ids[kind]
        for i, target in enumerate([None, *to]):
            if target:
                new = f"bastion-test-{n}-{i}"
                o = {**order(s, ids[target], target, new), "volume": name, "restore_mode": "new"}
                j = finish(s, s.call("POST", f"/api/snapshots/{snap}/restore-vm", o)["job_id"])
                p.step(f"{kind} → {target}: {j['message']}")
                kind, host, name = target, ids[target], new
            p.until(name, lambda: name in [v["name"] for v in s.get(f"/api/agents/{host}")["vms"] or []], 90)
            snap = backup(s, host, name)
            got = disks(s, snap, name)
            if not target:
                want = got
            assert got == want, f"{name}: {got} statt {want}"
            p.step(f"{name} auf {kind}: gesichert, {len(got) - 1} Platte(n) und {got[0]} Netzwerkkarte(n){' gleich' if target else ''}")
    p.step("Fertig, alles bestanden")


run(main)
