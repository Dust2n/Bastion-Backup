#!/usr/bin/env python3
"""Dauerlauf von Server und Agent mit ständig geänderten Daten.

  sudo rust/dauertest.py ORDNER RUST-SERVER AGENT MINUTEN

ORDNER darf es noch nicht geben, am besten im Arbeitsspeicher (/dev/shm).
Jede Runde ändert Dateien und sichert sie. Dazwischen spielt der Test alte
und neue Stände zurück und vergleicht jede Datei, prüft und räumt auf. In der
ersten Hälfte bricht er Server oder Agent mitten im Backup hart ab, in der
zweiten laufen beide durch: Dort fällt auf, wenn Speicher liegen bleibt.
"""
import sys

minutes = float(sys.argv[4])
sys.argv[4:] = []

import os, random, shutil, signal, time

from hilfen import *

port(18493)
KEEP = 7
rnd = random.Random(time.time_ns())


def change():
    """Ein Arbeitstag: Dateien ändern, verlängern, umbenennen, löschen, anlegen."""
    all = [os.path.join(d, f) for d, _, files in os.walk(p.SRC) for f in files if not os.path.islink(os.path.join(d, f))]
    for path in rnd.sample(all, min(25, len(all))):
        what = rnd.randrange(5)
        if what == 0 and len(all) > 400:
            os.remove(path)
        elif what == 1:
            os.rename(path, path + "x" if len(path) < 150 else os.path.join(p.SRC, f"kurz-{time.time_ns()}"))
        elif what == 2:
            with open(path, "ab") as f:
                f.write(rnd.randbytes(rnd.randrange(200_000)))
        else:
            size = os.path.getsize(path)
            with open(path, "r+b") as f:
                f.seek(rnd.randrange(size + 1))
                f.write(rnd.randbytes(rnd.randrange(50_000)))
    for _ in range(12):
        dir = f"{p.SRC}/neu/{rnd.randrange(20)}"
        os.makedirs(dir, exist_ok=True)
        with open(f"{dir}/{time.time_ns()}", "wb") as f:
            f.write(rnd.randbytes(rnd.choice((0, 100, 5000, 2_000_000))))
    while mib(p.SRC) > 300:  # nicht endlos wachsen
        all = [os.path.join(d, f) for d, _, files in os.walk(p.SRC) for f in files if not os.path.islink(os.path.join(d, f))]
        [os.remove(x) for x in rnd.sample(all, len(all) // 10)]


def idle(s):
    """Wartet, bis nichts mehr läuft. Eine geplante Wiederholung käme erst nach Minuten, die nächste Runde sichert ohnehin."""
    def none():
        all = s.get("/api/jobs?status=active&limit=50")
        for j in all:
            if j["status"] == "queued" and j["not_before"] > time.time() + 5:
                s.call("POST", f"/api/jobs/{j['id']}/cancel")
        return not all
    p.until("Vorgänge beendet", none, 180)


def used(x):
    kb = next(int(l.split()[1]) for l in open(f"/proc/{x.pid}/status") if l.startswith("RssAnon"))
    return f"{kb >> 10} MiB, {len(os.listdir(f'/proc/{x.pid}/fd'))} Dateien offen"


def mib(path):
    return sum(os.path.getsize(os.path.join(d, f)) for d, _, files in os.walk(path) for f in files if not os.path.islink(os.path.join(d, f))) >> 20


def main():
    p.make_data()
    srv = start_server()
    password = p.first_password()
    s = p.setup(password)
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    agent = start_agent()
    a = s.agent()
    plan = s.call("POST", "/api/plans", {"name": "Dauerlauf", "kind": "files", "paths": [p.SRC], "schedule": "", "keep_last": KEEP, "enabled": True,
                                         "use_snapshot": False, "storage_id": store, "targets": ["agent:" + a["id"]]})["id"]
    p.step(f"Server und Agent {a['version']} laufen")
    states, count, end, report = {}, dict.fromkeys(("Backups", "Rückspielungen", "Prüfungen", "Abstürze"), 0), time.time() + minutes * 60, time.time() + 60
    n, half = 0, time.time() + minutes * 30
    p.step(f"Bericht alle 10 Minuten, Ende in {minutes:.0f} Minuten")
    while time.time() < end:
        n += 1
        change()
        if n % 5 == 0 and time.time() < half:
            s.call("POST", f"/api/plans/{plan}/run")
            time.sleep(rnd.random() * 0.8)
            if rnd.random() < 0.5:
                stop(srv, signal.SIGKILL)
                srv = start_server()
                s = p.Server()
                s.login(password)
            else:
                stop(agent, signal.SIGKILL)
                agent = start_agent()
            s.agent()
            idle(s)
            count["Abstürze"] += 1
        want = p.tree(p.SRC)
        snap = s.backup(plan)
        states[snap] = want
        count["Backups"] += 1
        if n % 3 == 0:
            # Blöcke der letzten sechs Stunden rührt die Bereinigung nicht an
            old = time.time() - 7 * 3600
            for d, _, files in os.walk(p.STORE):
                [os.utime(os.path.join(d, f), (old, old)) for f in files]
            s.call("POST", "/api/maintenance/gc")
            time.sleep(1)
            idle(s)
        there = {x["id"] for x in s.get("/api/snapshots")}
        states = {k: v for k, v in states.items() if k in there}
        assert snap in there and len(there) <= KEEP + 6, there
        if n % 4 == 0:
            for id in {snap, rnd.choice(list(states))}:
                s.restore(id, states[id], "zurueck")
                shutil.rmtree(p.WORK + "/zurueck")
                count["Rückspielungen"] += 1
        if n % 10 == 0:
            job(s, "success", s.call("POST", f"/api/snapshots/{rnd.choice(list(states))}/verify")["job_id"])
            count["Prüfungen"] += 1
        bad = [x["id"] for x in s.get("/api/snapshots") if x["verified"] and not x["verify_ok"]]
        assert not bad, bad
        if time.time() > report:
            report = time.time() + 600
            p.step(f"{', '.join(f'{v} {k}' for k, v in count.items())}; Server {used(srv)}; Agent {used(agent)}; Quelle {mib(p.SRC)} MiB, Speicherort {mib(p.STORE)} MiB")
    for id in list(states):
        s.restore(id, states[id], "zurueck")
        shutil.rmtree(p.WORK + "/zurueck")
    p.step(f"{', '.join(f'{v} {k}' for k, v in count.items())}; Server {used(srv)}; Agent {used(agent)}. Zum Schluss alle {len(states)} Stände zurückgespielt. Alles gleich, fertig")


run(main)
