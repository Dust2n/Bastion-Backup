#!/usr/bin/env python3
"""Prüft iSCSI als Speicherort. Das NAS spielt der Linux-Kern dieses Rechners:

  sudo rust/iscsitest.py ORDNER SERVER AGENT

Braucht open-iscsi und targetcli-fb, legt damit zwei Ziele auf Port 3260 an und
entfernt sie wieder. Belegt werden in ORDNER etwa 1 GB.
"""
import os, subprocess, time

from hilfen import *

port(18447)
IQN = "iqn.2000-01.example.bastiontest:"
USER, KEY = "bastion", "geheim-1234"


def lio(*commands):
    for c in commands:
        p.sh("targetcli", *c.split(" "))


def clean():
    for name in ("offen", "chap"):
        subprocess.run(["targetcli", "/iscsi", "delete", IQN + name], capture_output=True)
        subprocess.run(["targetcli", "/backstores/fileio", "delete", "bastion-" + name], capture_output=True)


def main():
    p.make_data()
    want = p.tree(p.SRC)
    clean()
    for name in ("offen", "chap"):
        tpg = f"/iscsi/{IQN}{name}/tpg1"
        # Selbst angelegt: targetcli reserviert sonst den ganzen Platz
        with open(f"{root}/{name}.img", "wb") as f:
            f.truncate(12 << 30)
        lio(f"/backstores/fileio create bastion-{name} {root}/{name}.img", f"/iscsi create {IQN}{name}",
            f"{tpg}/luns create /backstores/fileio/bastion-{name}",
            f"{tpg} set attribute generate_node_acls=1 demo_mode_write_protect=0 authentication={int(name == 'chap')}")
    lio(f"/iscsi/{IQN}chap/tpg1 set auth userid={USER} password={KEY}")
    sessions = lambda: subprocess.run(["iscsiadm", "-m", "session"], capture_output=True, text=True).stdout.count(IQN)

    known = lambda: [d for d in (f"/{x}/iscsi/nodes/{IQN}chap" for x in ("var/lib", "etc")) if os.path.exists(d)]

    srv = start_server()
    s = p.setup(p.first_password())
    enroll(s)
    agent = start_agent()
    a = s.agent()["id"]
    refused(400, s, "POST", "/api/iscsi/find", {"address": "-x"})
    assert "antwortet nicht" in refused(400, s, "POST", "/api/iscsi/find", {"address": "127.0.0.1:3999"})
    r = s.call("POST", "/api/iscsi/find", {"address": "127.0.0.1"})
    assert {IQN + "offen", IQN + "chap"} <= {t["target"] for t in r["targets"]} and r["initiator"].startswith("iqn."), r
    chap, free = {"address": "127.0.0.1", "target": IQN + "chap"}, {"address": "127.0.0.1", "target": IQN + "offen"}
    refused(400, s, "POST", "/api/iscsi/connect", {**chap, "target": "iqn.x/../../etc"})
    for wrong in ({}, {"user": USER, "password": "falsch-123456"}):
        e = refused(400, s, "POST", "/api/iscsi/connect", {**chap, **wrong})
        assert "lehnt die Anmeldung ab" in e and r["initiator"] in e, e
    assert sessions() == 0 and not known()
    p.step("Ziele gefunden, falsche Anmeldung abgelehnt, nichts bleibt zurück")

    disk = lambda: [d for d in s.get("/api/disks")["disks"] if (d["target"] or {}).get("target", "").startswith(IQN)]
    names = s.call("POST", "/api/iscsi/connect", free)["disks"]
    assert [(d["name"], d["kind"], d["state"], d["smart"]) for d in disk()] == [(names[0], "iSCSI", "free", None)], disk()
    s.call("POST", "/api/iscsi/disconnect", free)
    assert disk() == [] and sessions() == 0
    s.call("POST", "/api/iscsi/connect", {**chap, "user": USER, "password": KEY})
    records = p.sh("find", *known(), "-type", "f", "-printf", "%m\\n").split()
    assert records and set(records) == {"600"}, records
    d = {k: disk()[0][k] for k in ("name", "serial", "size")}
    refused(400, s, "POST", "/api/disks", {"name": "x", "level": "raid1", "disks": [d, d]})
    store = s.call("POST", "/api/disks", {"name": "NAS", "level": "single", "fs": "ext4", "disks": [d]})["id"]
    row = lambda: next(x for x in s.get("/api/storages") if x["id"] == store)
    assert row()["online"] and (row()["kind"], row()["path"]) == ("iscsi", f"127.0.0.1:3260 {IQN}chap"), row()
    refused(409, s, "POST", "/api/iscsi/disconnect", chap)
    plan = s.call("POST", "/api/plans", {"name": "iSCSI", "kind": "files", "paths": [p.SRC], "enabled": True, "storage_id": store, "targets": ["agent:" + a]})["id"]
    snap = s.backup(plan)
    s.restore(snap, want, "zurück")
    p.step("Laufwerk mit Anmeldung verbunden, eingerichtet, gesichert, zurückgespielt")

    # Der Server hängt es beim Beenden aus und danach selbst wieder ein, auch ohne Sitzung
    assert stop(srv) == 0
    p.until("ausgehängt", lambda: "/run/bastion-server/" not in p.sh("findmnt", "-rno", "TARGET"), 15)
    p.sh("iscsiadm", "-m", "node", "-T", IQN + "chap", "--logout")
    srv = start_server()
    p.until("wieder da", lambda: row()["online"], 40)
    snap2 = s.backup(plan)
    p.step("Nach einem Neustart meldet sich der Server selbst wieder an")

    # Das NAS startet neu, während gesichert wird
    with open(p.SRC + "/neu.bin", "wb") as f:
        f.write(os.urandom(120 << 20))
    want = p.tree(p.SRC)
    lio(f"/iscsi/{IQN}chap/tpg1 disable")
    s.call("POST", f"/api/plans/{plan}/run")
    time.sleep(20)
    running = [j for j in s.get("/api/jobs") if j["type"] == "backup"][0]
    assert running["status"] in ("running", "queued"), running
    lio(f"/iscsi/{IQN}chap/tpg1 enable")
    job(s, "success", running["id"], 120)
    snap3 = max(s.get("/api/snapshots"), key=lambda x: x["time"])["id"]
    s.restore(snap3, want, "zurück2")
    p.step("20 Sekunden Ausfall des NAS überstanden, Inhalt gleich")

    # Woanders hin verschieben, dann weg damit
    main_store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    s.call("PUT", f"/api/plans/{plan}", {"name": "iSCSI", "kind": "files", "paths": [p.SRC], "enabled": True, "storage_id": main_store, "targets": ["agent:" + a], "move": 1})
    job(s, "success", s.call("POST", f"/api/plans/{plan}/move")["job_id"])
    s.call("DELETE", f"/api/storages/{store}")
    assert sessions() == 0 and not known()
    # Die Daten sind noch da und lassen sich wieder verwenden
    s.call("POST", "/api/iscsi/connect", {**chap, "user": USER, "password": KEY})
    keep = [k for k in s.get("/api/disks")["keep"] if set(k["disks"]) & {x["name"] for x in disk()}]
    again = s.call("POST", "/api/disks", {"name": "NAS wieder", "keep": keep[0]["id"]})["id"]
    assert next(x for x in s.get("/api/storages") if x["id"] == again)["kind"] == "iscsi"
    s.call("DELETE", f"/api/storages/{again}")
    # Von Hand eingehängt: wird angeboten und als Ordner verwendet
    name = s.call("POST", "/api/iscsi/connect", {**chap, "user": USER, "password": KEY})["disks"][0]
    at = root + "/platte"
    os.mkdir(at)
    p.sh("mount", f"/dev/{name}1", at)
    try:
        mine = lambda: [m for m in s.get("/api/disks")["mounted"] if m["path"] == at]
        m = mine()
        assert len(m) == 1 and m[0]["disks"] == [name] and m[0]["fs"] == "ext4" and m[0]["free"] > 9 << 30, m
        refused(409, s, "POST", "/api/iscsi/disconnect", chap)
        folder = s.call("POST", "/api/storages", {"name": "Platte", "kind": "local", "path": at})["id"]
        assert mine() == []
        s.call("DELETE", f"/api/storages/{folder}")
    finally:
        p.sh("umount", at)
    s.call("POST", "/api/iscsi/disconnect", chap)
    p.step("Eingehängte Platte angeboten und verwendet")
    stop(agent)
    assert stop(srv) == 0
    p.step("Getrennt, Anmeldung vergessen, Daten wiederverwendet. Fertig, alles bestanden")


try:
    run(main)
finally:
    clean()
