#!/usr/bin/env python3
"""Prüft den Agent auf einem echten Proxmox-Host.

  rust/pvetest.py ORDNER SERVER AGENT LAUFENDE-VM STEHENDE-VM SPEICHER

Die VMs werden mit ihrer Nummer angegeben. Die laufende braucht den
QEMU-Gastagenten und Platten auf LVM-Thin, ZFS oder Ceph, die stehende Platten
im Format Raw. Kopien kommen auf SPEICHER, der Test entfernt sie wieder. An
den VMs selbst ändert er nur eine Datei in der laufenden.
"""
import json, shutil, time

from hilfen import *

port(18453)
runs, off, storage = sys.argv[4:7]
copies = []


def qm(*a):
    return p.sh("qm", *a)


def conf(id):
    return dict(l.split(": ", 1) for l in qm("config", str(id)).splitlines() if ": " in l)


def guest(id, cmd):
    r = json.loads(qm("guest", "exec", str(id), "--timeout", "60", "--", "sh", "-c", cmd))
    assert r.get("exitcode") == 0, r
    return r.get("out-data", "").strip()


def answers(id):
    return subprocess.run(["qm", "guest", "cmd", str(id), "ping"], capture_output=True).returncode == 0


def ids():
    return {l.split()[0] for l in qm("list").splitlines()[1:]}


def path(volume):
    at = p.sh("pvesm", "path", volume).strip()
    # Mit KRBD hat die Platte einer ausgeschalteten VM kein Gerät
    return "rbd:" + "/".join(at.split("/")[-2:]) + ":conf=/etc/pve/ceph.conf" if at.startswith("/dev/rbd") else at


def mapped():
    """Als Gerät eingebundene Platten auf Ceph."""
    return p.sh("rbd", "showmapped") if shutil.which("rbd") else ""


def disks(c):
    out = []
    for k, v in c.items():
        if k.rstrip("0123456789") in ("scsi", "virtio", "sata", "ide") and "cdrom" not in v and "backup=0" not in v:
            out.append((k, v.split(",")[0]))
    return sorted(out)


def main():
    p.until("Gastagent", lambda: answers(runs), 120)
    run_conf, off_conf, before, devices = conf(runs), conf(off), ids(), mapped()
    start_server()
    password = p.first_password()
    s = p.setup(password)
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    start_agent()
    a = s.agent()
    vms = {v["name"]: v for v in p.until("VMs gemeldet", lambda: s.get(f"/api/agents/{a['id']}").get("vms"))}
    run_name, off_name = run_conf["name"], off_conf["name"]
    assert vms[run_name]["state"] == "Running" and vms[off_name]["state"] == "Off", vms
    target = next(t for t in s.get("/api/vm-targets") if t["agent_id"] == a["id"])["target"]
    assert target["kind"] == "proxmox" and storage in [x["name"] for x in target["storages"]], target
    p.step(f"Agent {a['version']} meldet {len(vms)} VMs, Speicher und Netze")

    # Ein Rest einer abgebrochenen Sicherung und ein fremder Snapshot
    mark = f"bastion-{time.time_ns()}"
    guest(runs, f"head -c 20000000 /dev/urandom > /root/probe.bin; echo {mark} > /root/probe.txt")  # absichtlich ohne sync
    want = guest(runs, "sha256sum /root/probe.bin /root/probe.txt")
    qm("snapshot", runs, "bastion1700000000")
    first = disks(run_conf)[0][1]
    if path(first).startswith("rbd:"):
        # Den Rest hatte der Agent noch eingebunden
        p.sh("rbd", "map", "--read-only", path(first).split(":")[1] + "@bastion1700000000")
    qm("snapshot", runs, "eigener")
    plan = {"name": "VMs", "kind": "vm", "paths": [run_name, off_name.upper()], "schedule": "0 3 * * *", "keep_last": 9, "enabled": True,
            "storage_id": store, "targets": ["agent:" + a["id"]]}
    plan_id = s.call("POST", "/api/plans", plan)["id"]

    def backup():
        s.call("POST", f"/api/plans/{plan_id}/run")
        n = p.until("Auftrag", lambda: max((j["id"] for j in s.get("/api/jobs?limit=5") if j["status"] in ("queued", "running")), default=None), 15)
        j = job(s, "success", n, 400)
        return j, j["log"] if isinstance(j["log"], str) else "\n".join(map(str, j["log"]))

    try:
        j, log = backup()
        left = qm("listsnapshot", runs)
        assert "bastion" not in left and "eigener" in left, left
        assert mapped() == devices, mapped()
    finally:
        qm("delsnapshot", runs, "eigener")
    assert "anwendungskonsistent" in log and "ausgeschaltet" in log, log
    assert ("backup=0" in log) == any("backup=0" in v for v in run_conf.values()), log
    assert "lock" not in conf(off) and conf(runs) == run_conf and conf(off) == off_conf, "Einstellungen der VMs verändert"
    snap1 = max(s.get("/api/snapshots"), key=lambda x: x["time"])
    p.step(f"Gesichert: {j['message']}. Reste entfernt, fremder Snapshot noch da")

    time.sleep(1.1)
    j, _ = backup()
    snap = max(s.get("/api/snapshots"), key=lambda x: x["time"])
    assert snap["id"] != snap1["id"] and snap["new_bytes"] < snap1["new_bytes"] / 4, (snap1, snap)
    p.step(f"Zweite Sicherung: {j['message']}")

    def restore(volume, name, **o):
        r = s.call("POST", f"/api/snapshots/{snap['id']}/restore-vm", {"agent_id": a["id"], "volume": volume, "name": name, "storage": storage, **o})
        return r["job_id"]

    # Die stehende VM kommt Byte für Byte zurück
    old = ids()
    j = job(s, "success", restore(off_name, "bprobe-aus"), 300)
    id = (ids() - old).pop()
    copies.append(id)
    new = conf(id)
    for k in ("cores", "memory", "ostype", "scsihw", "cpu", "bios"):
        assert new.get(k, off_conf.get(k)) == off_conf.get(k, new.get(k)), (k, new, off_conf)
    assert [k for k, _ in disks(new)] == [k for k, _ in disks(off_conf)] and "link_down=1" in new["net0"], new
    for (_, x), (_, y) in zip(disks(off_conf), disks(new)):
        # Öffnet auch Platten auf Ceph, die kein Gerät haben
        p.sh("qemu-img", "compare", "-f", "raw", "-F", "raw", path(x), path(y))
    p.step(f"Stehende VM zurück, Platten Byte für Byte gleich: {j['message']}")

    # Die laufende startet mit dem Stand, den der Gast beim Sichern hatte
    old = ids()
    j = job(s, "success", restore(run_name, "bprobe-läuft", start=True), 300)
    id = (ids() - old).pop()
    copies.append(id)
    assert conf(id)["name"] == "bprobe-l-uft" and qm("status", id).strip() == "status: running"
    p.until("Gastagent der Kopie", lambda: answers(id), 120)
    assert guest(id, "sha256sum /root/probe.bin /root/probe.txt") == want, "Dateien in der Kopie anders"
    rec = s.get("/api/restores")
    assert any("bprobe" in json.dumps(r, ensure_ascii=False) for r in rec), rec
    p.step(f"Laufende VM als Kopie gestartet, Dateien im Gast stimmen: {j['message']}")
    for id in copies[:]:
        remove(id)

    # Starttest: Die Kopie hat kein Netz und verschwindet wieder
    old = ids()
    uid = next(o.split("=")[1] for o in run_conf["smbios1"].split(",") if o.startswith("uuid="))
    rule = {"source": a["id"], "vm": uid, "target": a["id"], "storage": storage, "day": -1, "clock": "04:00", "recovery_switch": ""}
    s.call("PUT", "/api/boot-tests", rule)
    j = job(s, "success", s.call("POST", "/api/boot-tests", rule)["job_id"], 400)
    assert "geantwortet" in j["message"] and ids() == old, j["message"]
    p.step(j["message"])

    # Abbruch räumt auf
    n = restore(run_name, "bprobe-abbruch")
    p.until("neue VM", lambda: ids() - old, 30)
    s.call("POST", f"/api/jobs/{n}/cancel")
    job(s, "canceled", n)
    p.until("Aufgeräumt", lambda: ids() == old, 60)
    assert ids() == before
    assert mapped() == devices, mapped()
    p.step("Abgebrochene Wiederherstellung hinterlässt nichts. Fertig, alles bestanden")


def remove(id):
    """Löscht eine eigene Kopie."""
    assert conf(id)["name"].startswith("bprobe-"), conf(id)
    subprocess.run(["qm", "stop", id], capture_output=True)
    qm("destroy", id, "--purge")
    copies.remove(id)


try:
    run(main)
finally:
    for id in copies[:]:
        remove(id)
