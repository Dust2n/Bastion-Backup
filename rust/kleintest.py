#!/usr/bin/env python3
"""Misst Backup und Wiederherstellung vieler kleiner Dateien:

  sudo rust/kleintest.py ORDNER SERVER AGENT

Am besten im Arbeitsspeicher, sonst misst er die Platte. Sonst wie servertest.py.
"""
import os, time

from hilfen import *

port(18447)
FILES = 20000


def main():
    for d in range(FILES // 200):
        os.makedirs(f"{p.SRC}/{d}")
        for f in range(200):
            with open(f"{p.SRC}/{d}/datei-{f}", "wb") as x:
                x.write(os.urandom(5000 + 37 * f))
    start_server()
    s = p.setup(p.first_password())
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    start_agent()
    agent = s.agent()["id"]
    plan = s.call("POST", "/api/plans", {"name": "klein", "kind": "files", "paths": [p.SRC], "schedule": "0 3 * * *", "keep_last": 9,
                                         "enabled": True, "storage_id": store, "targets": ["agent:" + agent]})["id"]
    old = {x["id"] for x in s.get("/api/snapshots")}
    begun = time.monotonic()
    s.call("POST", f"/api/plans/{plan}/run")
    snap = p.until("Backup", lambda: next((x for x in s.get("/api/snapshots") if x["id"] not in old), None), 300)
    p.step(f"Backup: {FILES / (time.monotonic() - begun):.0f} Dateien/s")
    order = {"agent_id": agent, "volume": s.get(f"/api/snapshots/{snap['id']}")["volumes"][0]["key"], "target": root + "/zurueck", "paths": [], "overwrite": "replace"}
    begun = time.monotonic()
    job(s, "success", s.call("POST", f"/api/snapshots/{snap['id']}/restore", order)["job_id"], 600)
    p.step(f"Wiederherstellung: {FILES / (time.monotonic() - begun):.0f} Dateien/s")
    found = sum(len(f) for _, _, f in os.walk(root + "/zurueck"))
    assert found == FILES, found


run(main)
