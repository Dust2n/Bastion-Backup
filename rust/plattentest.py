#!/usr/bin/env python3
"""Prüft das Einrichten von Festplatten im Server.

  sudo rust/plattentest.py ORDNER SERVER AGENT JA-LÖSCHEN

LÖSCHT alle Platten, deren Seriennummer mit TESTDISK beginnt. Gebraucht
werden vier davon, gleich groß. Neben SERVER liegt der Ordner tools.
"""
import sys

assert sys.argv[4:] == ["JA-LÖSCHEN"], __doc__
sys.argv[4:] = []

import os, time

from hilfen import *

port(18505)
tools = os.path.dirname(server) + "/tools"


def main():
    p.sh("sysctl", "-qw", "dev.raid.speed_limit_min=5000000", "dev.raid.speed_limit_max=5000000")
    p.make_data()
    want = p.tree(p.SRC)
    srv = start_server()
    password = p.first_password()
    s = p.setup(password)
    s.call("POST", "/api/users", {"name": "zweite", "password": p.PASS, "role": "admin"})
    enroll(s)
    start_agent()
    agent = s.agent()

    def disks():
        return {d["serial"][-1]: d for d in s.get("/api/disks")["disks"] if d["serial"].startswith("TESTDISK")}

    def pick(*n):
        d = disks()
        return [{k: d[x][k] for k in ("name", "serial", "size")} for x in n]

    def create(level, *n, fs=""):
        return s.call("POST", "/api/disks", {"name": level, "level": level, "fs": fs, "disks": pick(*n)})["id"]

    def plan(id):
        return s.call("POST", "/api/plans", {"name": f"Ziel {id}", "kind": "files", "paths": [p.SRC], "schedule": "", "keep_last": 9, "enabled": True,
                                             "use_snapshot": False, "storage_id": id, "targets": ["agent:" + agent["id"]]})["id"]

    def drop(id, *plans):
        """Entfernt Auftrag und Speicherort, die Dateien bleiben liegen."""
        for x in s.get("/api/snapshots"):
            if x["plan_id"] in plans:
                s.call("POST", "/api/deletion-requests", {"snapshot_id": x["id"]})
        other = p.Server()
        other.call("POST", "/api/login", {"name": "zweite", "password": p.PASS})
        for x in [x for x in other.get("/api/deletion-requests") if x["state"] == "open"]:
            other.call("POST", f"/api/deletion-requests/{x['id']}/approve")
        for x in plans:
            s.call("DELETE", f"/api/plans/{x}")
        if plans:
            n = len([x for x in s.get("/api/audit") if x["action"] == "gc"])
            s.call("POST", "/api/maintenance/gc")
            p.until("Bereinigung", lambda: len([x for x in s.get("/api/audit") if x["action"] == "gc"]) > n)
        s.call("DELETE", f"/api/storages/{id}")

    row = lambda id: next(x for x in s.get("/api/storages") if x["id"] == id)
    raid = lambda id: next(iter(v for v in s.get("/api/disks")["raids"].values()))

    # Was darf man anfassen?
    found = s.get("/api/disks")["disks"]
    system = [d for d in found if d["state"] == "system"]
    assert len(system) == 1 and len(disks()) == 4, found
    assert all_ok(disks()), disks()
    print("  ", *(f"{d['name']} {d['model']} {d['kind']} {d['state']} {d['smart']}" for d in found), sep="\n  ", flush=True)
    bad = [({k: system[0][k] for k in ("name", "serial", "size")}, "wird benutzt"),
           ({**pick("0")[0], "serial": "ANDERE"}, "nicht mehr da"), ({**pick("0")[0], "size": 5}, "nicht mehr da")]
    for d, text in bad:
        got = refused(400, s, "POST", "/api/disks", {"name": "x", "level": "single", "disks": [d]})
        assert text in got, got
    for level, n in (("raid1", "0"), ("raid5", "01"), ("raid6", "012"), ("raid0", "01"), ("single", "01")):
        refused(400, s, "POST", "/api/disks", {"name": "x", "level": level, "disks": pick(*n)})
    assert "doppelt" in refused(400, s, "POST", "/api/disks", {"name": "x", "level": "raid1", "disks": pick("0", "0")})
    p.step("Platten und SMART-Werte erkannt, Systemplatte und falsche Angaben abgelehnt")

    # Einzelne Platte, entfernen und mit ihren Daten wieder aufnehmen
    id = create("single", "0")
    pl = plan(id)
    snap = s.backup(pl)
    s.restore(snap, want, "einzeln")
    assert disks()["0"]["state"] == "storage" and disks()["0"]["storages"] == [id], disks()
    refused(400, s, "POST", "/api/disks", {"name": "x", "level": "single", "disks": pick("0")})
    drop(id, pl)
    assert disks()["0"]["state"] == "data"
    keep = [k for k in s.get("/api/disks")["keep"] if k["disks"] == [disks()["0"]["name"]]]
    assert len(keep) == 1 and keep[0]["fs"] == "ext4", keep
    id = s.call("POST", "/api/disks", {"name": "Wieder", "keep": keep[0]["id"]})["id"]
    assert row(id)["online"]
    drop(id)
    p.step("Einzelne Platte eingerichtet, gesichert, zurückgespielt, entfernt und wieder aufgenommen")

    # Spiegelung mit Ausfall
    id = create("raid1", "0", "1")
    pl = plan(id)
    snap = s.backup(pl)
    p.until("RAID abgeglichen", lambda: raid(id)["action"] == "idle", 120)
    r = raid(id)
    assert r["level"] == "raid1" and r["missing"] == 0, r
    assert "fehlt keine" in refused(400, s, "POST", f"/api/storages/{id}/disk", pick("2")[0])
    md = "/dev/" + next(iter(s.get("/api/disks")["raids"]))
    part = f"/dev/{disks()['1']['name']}1"
    p.sh(tools + "/mdadm", md, "--fail", part)
    assert raid(id)["missing"] == 1, raid(id)
    s.restore(snap, want, "ohne-zweite")
    s.backup(pl)
    p.step("Eine Platte des RAID 1 ausgefallen: sichern und zurückspielen gehen weiter")

    # Neustart mit fehlender Platte
    stop(srv)
    p.sh("umount", md)
    p.sh(tools + "/mdadm", "--stop", md)
    p.sh("wipefs", "-a", "-f", part)
    srv = start_server()
    s = p.Server()
    s.login(password)
    s.agent()
    s.backup(pl)
    assert raid(id)["missing"] == 1
    problems = p.until("Meldung", lambda: [w for w in s.get("/api/dashboard")["warnings"] if "RAID" in w], 60)
    print("  ", problems, flush=True)
    s.call("POST", f"/api/storages/{id}/disk", pick("2")[0])
    p.until("Ersatzplatte übernommen", lambda: raid(id)["missing"] == 0, 180)
    s.restore(snap, want, "ersetzt")
    p.step("Neustart ohne die Platte, Ersatzplatte aufgenommen und abgeglichen")

    # Verbund mit Daten wieder aufnehmen
    drop(id, pl)
    keep = [k for k in s.get("/api/disks")["keep"] if k["id"].startswith("raid:") and disks()["0"]["name"] in k["disks"]]
    assert len(keep) == 1, s.get("/api/disks")
    id = s.call("POST", "/api/disks", {"name": "Verbund", "keep": keep[0]["id"]})["id"]
    assert row(id)["online"] and raid(id)["missing"] == 0
    drop(id)
    p.step("RAID samt Daten entfernt und wieder aufgenommen")

    for level, n, factor in (("raid5", "012", 2), ("raid6", "0123", 2), ("raid10", "0123", 2)):
        id = create(level, *n)
        total, one = row(id)["total"], disks()["0"]["size"]
        assert raid(id)["level"] == level and one * factor * 0.85 < total < one * factor, (level, total, one)
        pl = plan(id)
        s.restore(s.backup(pl), want, level)
        drop(id, pl)
    p.step("RAID 5, 6 und 10 über belegte Platten eingerichtet, gesichert und zurückgespielt")

    assert "Dateisystem" in refused(400, s, "POST", "/api/disks", {"name": "x", "level": "single", "fs": "ntfs", "disks": pick("0")})
    for fs, level, n in (("xfs", "single", "0"), ("btrfs", "single", "0"), ("xfs", "raid5", "012"), ("btrfs", "raid1", "01")):
        id = create(level, *n, fs=fs)
        kinds = [l.split()[2] for l in open("/proc/self/mounts") if l.split()[1].startswith("/run/bastion-server/") and l.split()[1].endswith(f"/{id}")]
        assert kinds == [fs], kinds
        pl = plan(id)
        snap = s.backup(pl)
        stop(srv)
        p.sh("umount", *[l.split()[1] for l in open("/proc/self/mounts") if l.split()[1].endswith(f"/{id}")])
        srv = start_server()
        s = p.Server()
        s.login(password)
        s.agent()
        p.until(f"{fs} wieder online", lambda: row(id)["online"], 60)
        s.restore(snap, want, fs + level)
        drop(id, pl)
    p.step("XFS und Btrfs einzeln und im RAID, auch nach einem Neustart. Fertig, alles bestanden")
    stop(srv)


def all_ok(d):
    return all(x["smart"] and x["smart"]["state"] == "ok" for x in d.values())


run(main)
