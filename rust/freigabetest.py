#!/usr/bin/env python3
"""Prüft Freigaben als Speicherort, am besten auf einem frisch installierten
Linux ohne cifs-utils und nfs-common.

  sudo rust/freigabetest.py ORDNER SERVER AGENT NAS BENUTZER PASSWORT

Auf dem NAS gibt es die leeren SMB-Freigaben „backup“ (mit dem Ordner
unter/ordner) und „lesen“ (nur Lesen) sowie die NFS-Freigaben /nas/nfs
und /nas/zu (ohne no_root_squash).
"""
import sys

nas, user, secret = sys.argv[4:7]
sys.argv[4:] = []

import glob, hashlib, os, subprocess, time

from hilfen import *

port(18504)


def mounts():
    own = "/run/bastion-server/" + hashlib.sha256(p.DATA.encode()).hexdigest()[:12] + "/"
    with open("/proc/mounts") as f:
        return [l.split() for l in f if own in l]


def main():
    p.make_data()
    srv = start_server()
    password = p.first_password()
    s = p.setup(password)
    new = lambda kind, path, name="Neu", u=user, pw=secret: {"name": name, "kind": kind, "path": path, "username": u, "password": pw}

    for want, body in {
        "Bitte so angeben": new("smb", "nas"),
        "Name gibtesnicht.invalid ist nicht bekannt": new("smb", "\\\\gibtesnicht.invalid\\x"),
        "Passwort falsch": new("smb", f"\\\\{nas}\\backup", pw="falsch"),
        "gibt es auf dem NAS nicht": new("smb", f"\\\\{nas}\\fehlt"),
        "nicht schreiben": new("smb", f"\\\\{nas}\\lesen"),
        "bitte so angeben": new("nfs", "/nas/nfs"),
        # Bei NFS 3 verrät das NAS nicht, dass es den Ordner nicht gibt
        "/nas/fehlt: D": new("nfs", f"{nas}:/nas/fehlt"),
        "no_root_squash": new("nfs", f"{nas}:/nas/zu"),
        "antwortet nicht auf Port": new("smb", "\\\\127.0.0.1\\x"),
    }.items():
        begun = time.time()
        text = refused(400, s, "POST", "/api/storages", body)
        print(f"  {time.time() - begun:4.1f} s  {text.strip()}", flush=True)
        assert want.lower() in text.lower(), (want, text)
        assert secret not in text
    assert not mounts(), mounts()
    assert len(s.get("/api/storages")) == 2, "abgelehnter Speicherort steht in der Liste"
    p.step("Neun falsche Eingaben mit passender Meldung abgelehnt, nichts bleibt eingehängt")

    where = {"SMB": s.call("POST", "/api/storages", new("smb", f"//{nas}/backup/unter/ordner/", "SMB"))["id"],
             "NFS": s.call("POST", "/api/storages", new("nfs", f"{nas}:/nas/nfs", "NFS"))["id"]}
    refused(409, s, "POST", "/api/storages", new("smb", f"\\\\{nas}\\BACKUP\\unter\\ordner"))
    row = lambda n: next(x for x in s.get("/api/storages") if x["id"] == where[n])
    assert row("SMB")["path"] == f"\\\\{nas}\\backup\\unter\\ordner" and secret not in str(s.get("/api/storages"))
    assert all(row(n)["online"] and row(n)["total"] for n in where)
    enroll(s)
    start_agent()
    a = s.agent()
    plan = {n: s.call("POST", "/api/plans", {"name": n, "kind": "files", "paths": [p.SRC], "schedule": "", "keep_last": 9, "enabled": True,
                                             "use_snapshot": False, "storage_id": id, "targets": ["agent:" + a["id"]]})["id"] for n, id in where.items()}
    want = p.tree(p.SRC)
    snap = {}
    for n in where:
        snap[n] = s.backup(plan[n])
        s.restore(snap[n], want, "zurueck-" + n)
        job(s, "success", s.call("POST", f"/api/snapshots/{snap[n]}/verify")["job_id"])
    p.step("Gesichert, geprüft und gleich zurückgespielt: " + ", ".join(sorted(f"{m[2]} {dict(o.split('=') for o in m[3].split(',') if '=' in o).get('vers')}" for m in mounts())))

    # Wie nach einem Neustart des Rechners
    stop(srv)
    dirs = [m[1] for m in mounts()]
    for d in dirs:
        p.sh("umount", d)
        os.rmdir(d)
    srv = start_server()
    s = p.Server()
    s.login(password)
    s.agent()
    for n in where:
        s.backup(plan[n])
    assert sorted(m[1] for m in mounts()) == sorted(dirs), mounts()
    p.step("Nach einem Neustart verbindet der Server beide von selbst")

    # NAS nicht erreichbar: Es darf nichts auf der eigenen Platte landen
    for d in dirs:
        p.sh("umount", "-l", d)
    p.sh("ip", "route", "add", "unreachable", nas)
    try:
        for n in where:
            assert not row(n)["online"], row(n)
            j = s.call("POST", f"/api/plans/{plan[n]}/run")
            assert j["queued"] == 1
        bad = p.until("beide gescheitert", lambda: len(x := [j for j in s.get("/api/jobs") if j["status"] == "failed"]) >= 2 and x, 120)
        assert all("antwortet nicht" in j["message"] for j in bad), [j["message"] for j in bad]
        assert not [f for d in dirs for f in glob.glob(d + "/*")], "Backup neben der Freigabe"
    finally:
        p.sh("ip", "route", "del", "unreachable", nas)
    p.until("NAS wieder da", lambda: all(row(n)["online"] for n in where), 60)
    for n in where:
        s.backup(plan[n])
        s.restore(snap[n], want, "nochmal-" + n)
    p.step("NAS weg: Backup scheitert mit Meldung und nichts landet auf dem Server. Danach geht es weiter")

    text = refused(400, s, "PUT", f"/api/storages/{where['SMB']}", {"username": user, "password": "falsch"})
    assert "Passwort falsch" in text and row("SMB")["online"]
    s.call("PUT", f"/api/storages/{where['SMB']}", {"username": "ARBEIT\\" + user, "password": secret})
    s.backup(plan["SMB"])
    p.step("Neues Passwort gilt erst, wenn das NAS es annimmt")

    # Backups eines anderen Servers: Seine Blöcke dürfen nicht als eigene gelten
    old, p.DATA, p.STORE = p.DATA, p.DATA + "-zweiter", p.STORE + "-zweiter"
    stop(srv)
    srv = start_server()
    s2 = p.setup(p.first_password())
    for body in (new("smb", f"\\\\{nas}\\backup\\unter\\ordner"), new("nfs", f"{nas}:/nas/nfs")):
        text = refused(400, s2, "POST", "/api/storages", body)
        assert "eines anderen Bastion-Servers" in text, text
    stop(srv)
    p.DATA = old
    srv = start_server()
    s = p.Server()
    s.login(password)
    p.step("Freigabe mit Backups eines anderen Servers abgelehnt")

    gone = s.call("POST", "/api/storages", new("smb", f"\\\\{nas}\\backup", "Weg"))["id"]
    n = len(mounts())
    s.call("DELETE", f"/api/storages/{gone}")
    assert len(mounts()) == n - 1
    stop(srv)
    for d in dirs:
        assert os.listdir(d), "Freigabe leer"
        p.sh("umount", d)
    p.step("Entfernter Speicherort ist gelöst, seine Dateien bleiben. Fertig, alles bestanden")


run(main)
