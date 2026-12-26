#!/usr/bin/env python3
"""Prüft, was passiert, wenn ein NAS mitten im Betrieb ausfällt.

  sudo rust/nastest.py ORDNER SERVER AGENT FREIGABE AUS AN

FREIGABE ist ein leerer, eingehängter Ordner auf einem anderen Rechner. AUS
und AN sind Befehle, die diesen Rechner anhalten und weiterlaufen lassen.
Danach steht in FREIGABE ein Speicherort von diesem Test.
"""
import sys

share, off, on = sys.argv[4:7]
sys.argv[4:] = []

import os, subprocess, time

from hilfen import *

port(18503)


def took(s, path):
    begun = time.time()
    r = s.get("/api/" + path)
    return r, time.time() - begun


def main():
    assert os.path.ismount(share) and not os.listdir(share), "FREIGABE muss leer und eingehängt sein"
    p.make_data()
    srv = start_server()
    password = p.first_password()
    s = p.setup(password)
    nas = s.call("POST", "/api/storages", {"name": "NAS", "kind": "local", "path": share})["id"]
    local = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    start_agent()
    a = s.agent()

    def plan(name, store):
        return s.call("POST", "/api/plans", {"name": name, "kind": "files", "paths": [p.SRC], "schedule": "", "keep_last": 9, "enabled": True,
                                             "use_snapshot": False, "storage_id": store, "targets": ["agent:" + a["id"]]})["id"]
    remote, near = plan("NAS", nas), plan("Lokal", local)
    want = p.tree(p.SRC)
    snap = s.backup(remote)
    s.backup(near)
    p.step("Auf NAS und lokal gesichert")

    subprocess.run(off, shell=True, check=True)
    time.sleep(3)
    try:
        slow = {}
        for n in range(4):
            for path in ("dashboard", "storages", "agents", "jobs?limit=300", "snapshots", "plans"):
                r, t = took(s, path)
                slow[path] = max(t, slow.get(path, 0))
                if path == "storages":
                    x = next(x for x in r if x["id"] == nas)
                    assert not x["online"] and "antwortet nicht" in x["error"], x
                    assert next(x for x in r if x["id"] == local)["online"], r
            time.sleep(2)
        p.step("NAS aus, langsamste Antworten: " + ", ".join(f"{k} {v:.1f} s" for k, v in slow.items()))
        assert max(slow.values()) < 8, slow
        begun = time.time()
        s.backup(near)
        p.step(f"Lokales Backup läuft trotzdem, nach {time.time() - begun:.1f} s fertig")
        # Nach 30 Sekunden gibt er auf. Liegt der letzte Zugriff noch im Kern, bleibt
        # der Rest des Prozesses, bis das NAS wieder da ist
        try:
            stop(srv, wait=45)
            p.step("Server beendet, obwohl das NAS fehlt")
        except subprocess.TimeoutExpired:
            p.step("Der Server wartet beim Beenden auf das NAS")
            srv.kill()
    finally:
        subprocess.run(on, shell=True, check=True)
    srv.wait(120)
    start_server()
    s = p.Server()
    s.login(password)
    p.until("NAS wieder da", lambda: next(x for x in s.get("/api/storages") if x["id"] == nas)["online"], 200)
    s.agent()
    s.restore(snap, want, "zurueck")
    s.backup(remote)
    job(s, "success", s.call("POST", f"/api/snapshots/{snap}/verify")["job_id"])
    p.step("NAS wieder an: zurückgespielt, geprüft und neu gesichert, alles gleich. Fertig")


run(main)
