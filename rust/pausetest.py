#!/usr/bin/env python3
"""Hält Backup, Wiederherstellung, Prüfung und Umzug an, bremst sie und lässt
sie zu Ende laufen:

  sudo rust/pausetest.py ORDNER SERVER AGENT

Braucht 2 GB Platz. Sonst wie servertest.py.
"""
import hashlib, os, time

from hilfen import *

port(18446)


def files(root):
    """Pfad und Prüfsumme aller Dateien."""
    out = {}
    for d, _, fs in os.walk(root):
        for f in fs:
            path = os.path.join(d, f)
            if not os.path.islink(path):
                with open(path, "rb") as x:
                    out[os.path.relpath(path, root)] = hashlib.file_digest(x, "sha256").hexdigest()
    return out


def control(s, id, limit=True):
    """Hält einen laufenden Vorgang an, bremst ihn und lässt ihn zu Ende laufen."""
    path, state = f"/api/jobs/{id}/control", lambda: s.get(f"/api/jobs/{id}")
    p.until("Vorgang lässt sich steuern", lambda: state().get("control"))
    s.call("POST", path, {"paused": True})
    assert state()["status"] == "paused", state()
    p.until("pausiert", lambda: "Pausiert" in state()["log"])
    time.sleep(5)  # der Agent meldet sich alle drei Sekunden
    held = state()
    time.sleep(5)
    now = state()
    assert (now["bytes"], now["percent"], now["status"]) == (held["bytes"], held["percent"], "paused"), (held, now)
    if limit:
        s.call("POST", path, {"kbps": 4096})
        s.call("POST", path, {"paused": False})
        p.until("gebremst weiter", lambda: state()["bytes"] > now["bytes"], 60)
        time.sleep(3)
        a = state()
        time.sleep(7)
        b = state()
        assert b["status"] == "running" and b["kbps"] == 4096, b
        rate = (b["bytes"] - a["bytes"]) / 7 / 1024
        assert rate < 3 * 4096, f"{rate:.0f} KiB/s trotz Grenze"
        s.call("POST", path, {"kbps": 0})
    else:
        s.call("POST", path, {"paused": False})
    job(s, "success", id)
    assert "Fortgesetzt" in state()["log"]
    refused(409, s, "POST", path, {"paused": True})


def quota(process, percent):
    """Gibt einem Programm nur einen Teil eines Prozessorkerns."""
    group = "/sys/fs/cgroup/pausetest"
    os.makedirs(group, exist_ok=True)
    for name, value in (("cpu.max", f"{percent * 1000} 100000" if percent else "max"), ("cgroup.procs", process.pid)):
        with open(f"{group}/{name}", "w") as f:
            f.write(str(value))


def main():
    p.make_data()
    srv = start_server()
    s = p.setup(p.first_password())
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    second = s.call("POST", "/api/storages", {"name": "Zwei", "kind": "local", "path": p.WORK + "/speicher2"})["id"]
    enroll(s)
    agent = start_agent()
    a = s.agent()["id"]
    src = p.WORK + "/gross"
    os.makedirs(src)
    for n in range(4):
        with open(f"{src}/{n}", "wb") as f:
            for _ in range(24):
                f.write(os.urandom(16 << 20))
    plan = {"name": "Groß", "kind": "files", "paths": [src], "enabled": True, "storage_id": store, "targets": ["agent:" + a], "bandwidth_kbps": 8192}
    id = s.call("POST", "/api/plans", plan)["id"]
    s.call("POST", f"/api/plans/{id}/run")
    run = lambda: [j["id"] for j in s.get("/api/jobs") if j["type"] == "backup" and j["plan_id"] == id]
    control(s, p.until("Backup läuft", run)[0])
    snap = max(s.get("/api/snapshots"), key=lambda x: x["time"])["id"]
    p.step("Backup angehalten, gebremst, fortgesetzt")
    quota(agent, 40)  # sonst ist im Arbeitsspeicher alles fertig, bevor er vom Anhalten erfährt
    r = s.call("POST", f"/api/snapshots/{snap}/restore", {"volume": src, "paths": [], "target": p.WORK + "/gross-neu", "overwrite": "always"})
    control(s, r["job_id"])
    quota(agent, None)
    want = files(src)
    assert sorted(files(p.WORK + "/gross-neu").values()) == sorted(want.values())
    p.step("Wiederherstellung angehalten, gebremst, fortgesetzt, Inhalt gleich")
    control(s, s.call("POST", f"/api/snapshots/{snap}/verify")["job_id"], False)
    s.call("PUT", f"/api/plans/{id}", {**plan, "storage_id": second, "move": 1})
    control(s, s.call("POST", f"/api/plans/{id}/move")["job_id"])
    job(s, "success", s.call("POST", f"/api/snapshots/{snap}/verify")["job_id"])
    s.call("DELETE", f"/api/plans/{id}")
    stop(agent)
    assert stop(srv) == 0
    p.step("Prüfung und Umzug angehalten, gebremst, fortgesetzt. Fertig, alles bestanden")


run(main)
