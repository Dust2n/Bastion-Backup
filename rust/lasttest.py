#!/usr/bin/env python3
"""Misst den Server mit vielen gespielten Geräten und langem Verlauf.

  sudo rust/lasttest.py ORDNER RUST-SERVER GERÄTE [TAGE]

ORDNER darf es noch nicht geben. Alle Geräte sind verbunden, die Datenbank
enthält je Gerät und Tag einen Vorgang. Gemessen werden die Abfragen jeder
Seite, erst in Ruhe und dann, während alle Geräte auf einmal sichern.
"""
import sys

devices, days = int(sys.argv[3]), int(sys.argv[4]) if len(sys.argv) > 4 else 180
sys.argv[3:] = ["-"]

import asyncio, hashlib, json, multiprocessing, os, random, resource, sqlite3, ssl, statistics, time

from hilfen import *

PORT = int(os.environ.get("LASTTEST_PORT", 18483))
port(PORT)
os.environ["MALLOC_ARENA_MAX"] = "2"  # wie im Dienst
SECRET, DAY = "geheim", 86400
BLOCK, BLOCKS = 256 << 10, 8
SECONDS = 200 / devices  # so lange dauert ein gespieltes Backup
PAGES = {
    "Übersicht": ["dashboard", "jobs?status=active&limit=1000", "agents", "stats?days=30"],
    "Systeme": ["agents", "jobs?limit=300"],
    "Einzelnes System": ["agents/g0"],
    "Aufträge": ["plans", "stats?days=30"],
    "Backups": ["snapshots", "restores"],
    "Aktivitäten": ["jobs?offset=0", "jobs?offset=0&q=pc-01", "jobs?offset=9000&sort=name", "jobs?offset=0&limit=5000"],
    "Protokolle": ["audit?offset=0", "audit?offset=0&q=pc-01", "audit?offset=0&action=*failed*,job:*"],
}


def fill(store, plan):
    """Ein Verlauf, wie er nach `days` Tagen aussieht."""
    now, rnd = int(time.time()), random.Random(1)
    db = sqlite3.connect(p.DATA + "/bastion.db", timeout=20)
    secret = hashlib.sha256(SECRET.encode()).hexdigest()
    layout = json.dumps({"firmware": "uefi", "disks": [{"name": f"Platte {i}", "size": 1 << 39, "partitions": [{"size": 1 << 30}] * 4} for i in range(2)]})
    with db:
        db.executemany("INSERT INTO agents(id,hostname,os,os_version,arch,version,ips,macs,secret_hash,enrolled,last_seen,layout,hardware,machine_id) "
                       "VALUES(?,?,'windows','Windows 11 Pro','amd64','1.0','[\"192.0.2.1\"]','[]',?,?,?,?,'{\"model\":\"Modell 1\"}',?)",
                       [(f"g{i}", f"PC-{i:04}", secret, now - days * DAY, now - DAY, layout, f"m{i}") for i in range(devices)])
        job, log = 1000, "12:00:00 C: 123456 Dateien, 43,7 GB gelesen, 1,3 GB neu\n" * 12
        # GFS: 7 Tage, 4 Wochen, 6 Monate
        kept = {*range(7), *range(7, 35, 7), *range(35, days, 30)}
        jobs, snaps, audit = [], [], []
        for d in range(days, 0, -1):
            for i in range(devices):
                job += 1
                at, good = now - d * DAY + rnd.randrange(3 * 3600), rnd.random() > 0.03
                snap = f"s{job}" if good else ""
                jobs.append((job, f"g{i}", plan, '{"plan_id":1,"kind":"image","paths":[]}', "success" if good else "failed", "43,7 GB gelesen", log, 40 << 30, 40 << 30,
                             snap, at, at, at + 600, "Zeitplan", store))
                if good and d - 1 in kept:
                    data = {"id": snap, "agent_id": f"g{i}", "hostname": f"PC-{i:04}", "kind": "image", "os": "windows", "plan_id": plan, "layout": json.loads(layout),
                            "time": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(at)), "volumes": [{"key": "C:", "root": "C:", "bytes": 40 << 30, "note": rnd.randbytes(6000).hex()}]}
                    snaps.append((snap, f"g{i}", plan, at, json.dumps(data), 40 << 30, 1 << 30, store, job))
                if rnd.random() < 0.2:
                    audit.append((at, "admin", "login", "192.0.2.7"))
        db.executemany("INSERT INTO jobs(id,agent_id,plan_id,type,params,status,percent,message,log,bytes,total,snapshot_id,created,started,finished,created_by,storage_id) "
                       "VALUES(?,?,?,'backup',?,?,100,?,?,?,?,?,?,?,?,?,?)", jobs)
        db.executemany("INSERT INTO snapshots(id,agent_id,plan_id,time,kind,data,files,bytes,new_bytes,storage_id,job_id) VALUES(?,?,?,?,'image',?,123456,?,?,?,?)", snaps)
        db.executemany("INSERT INTO audit(time,user,action,detail) VALUES(?,?,?,?)", audit)
    db.close()
    size = sum(os.path.getsize(p.DATA + "/" + f) for f in os.listdir(p.DATA) if f.startswith("bastion.db"))
    return len(jobs), len(snaps), size


# ---------- Die Geräte, in einem eigenen Prozess ----------


def packed(b):
    """Ein gültiges zstd-Paket ohne Verkleinerung."""
    out, parts = [b"\x28\xb5\x2f\xfd\xa0", len(b).to_bytes(4, "little")], range(0, len(b), 128 << 10)
    for at in parts:
        part = b[at:at + (128 << 10)]
        out += [((at == parts[-1]) | len(part) << 3).to_bytes(3, "little"), part]
    return b"".join(out)


class Device:
    def __init__(self, i, ctx, took):
        self.i, self.ctx, self.took, self.line = i, ctx, took, None

    async def call(self, method, path, body=b"", what=None):
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
        if not self.line:
            self.line = await asyncio.open_connection("127.0.0.1", PORT, ssl=self.ctx, limit=1 << 20)
        r, w = self.line
        begun = time.perf_counter()
        w.write(f"{method} {path} HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer agent:g{self.i}:{SECRET}\r\nContent-Length: {len(body)}\r\n\r\n".encode() + body)
        await w.drain()
        head = (await r.readuntil(b"\r\n\r\n")).decode().lower()
        size = next((int(l.split(":")[1]) for l in head.split("\r\n") if l.startswith("content-length:")), 0)
        data = await r.readexactly(size)
        assert head.split()[1][0] == "2", (path, head.split("\r\n")[0], data[:300])
        if what:
            self.took.append((what, time.perf_counter() - begun))
        return json.loads(data) if data else None

    async def run(self):
        info = {"hostname": f"PC-{self.i:04}", "os": "windows", "os_version": "Windows 11 Pro", "arch": "amd64", "version": "1.0", "machine_id": f"m{self.i}",
                "ips": ["192.0.2.1"], "macs": [], "lists": True}
        await asyncio.sleep(random.random() * 5)
        while True:
            job = await self.call("POST", "/api/agent/poll", info)
            if job and job["type"] == "backup":
                await self.backup(job["id"])

    async def backup(self, id):
        blocks = [os.urandom(BLOCK) for _ in range(BLOCKS)]
        ids = [hashlib.sha256(b).hexdigest() for b in blocks]
        await self.call("POST", "/api/agent/chunks/missing", {"ids": ids}, "Blöcke abfragen")
        for n, (name, b) in enumerate(zip(ids, blocks)):
            await self.call("PUT", "/api/agent/chunks/" + name, packed(b), "Block speichern")
            await asyncio.sleep(SECONDS / BLOCKS)
            if n % 3 == 0:
                await self.call("POST", f"/api/agent/jobs/{id}/progress", {"percent": n * 10, "bytes": n * BLOCK, "total": BLOCKS * BLOCK, "log": ["weiter"]}, "Fortschritt melden")
        await self.call("POST", "/api/agent/snapshots", {"id": f"neu{id}", "hostname": f"PC-{self.i:04}", "os": "windows", "volumes": [{"key": "C:", "tree": []}]}, "Backup eintragen")
        await self.call("POST", f"/api/agent/jobs/{id}/result", {"success": True, "message": "fertig"}, "Ergebnis melden")


def fleet(out, stop):
    async def main():
        ctx, took = ssl.create_default_context(), []
        ctx.check_hostname, ctx.verify_mode = False, ssl.CERT_NONE
        tasks = [asyncio.create_task(Device(i, ctx, took).run()) for i in range(devices)]
        while not stop.is_set():
            await asyncio.sleep(0.2)
            for t in tasks:
                if t.done():
                    out.put(repr(t.exception()))
                    return
        out.put(took)
    asyncio.run(main())


# ---------- Messen ----------


def usage(pid):
    """CPU-Sekunden, belegter Speicher und geschriebene Bytes."""
    cpu = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
    kb = next(int(l.split()[1]) for l in open(f"/proc/{pid}/status") if l.startswith("RssAnon"))
    wrote = next(int(l.split()[1]) for l in open(f"/proc/{pid}/io") if l.startswith("write_bytes"))
    return (int(cpu[11]) + int(cpu[12])) / os.sysconf("SC_CLK_TCK"), kb >> 10, wrote


def pages(s, rounds):
    ms = {}
    for _ in range(rounds):
        for page, paths in PAGES.items():
            for path in paths:
                begun = time.perf_counter()
                size = len(s.call("GET", "/api/" + path, raw=True))
                ms.setdefault((page, path), []).append(((time.perf_counter() - begun) * 1000, size))
    return ms


def show(title, ms):
    print(f"\n{title:<50}{'Mitte':>9}{'höchstens':>11}{'Größe':>10}")
    for (page, path), v in ms.items():
        t = [x[0] for x in v]
        print(f"  {page:<18}{path:<30}{statistics.median(t):>6.0f} ms{max(t):>8.0f} ms{v[-1][1] / 1024:>7.0f} KB")


def main():
    os.makedirs(p.STORE)
    srv = start_server()
    password = p.first_password()
    s = p.setup(password)
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    plan = s.call("POST", "/api/plans", {"name": "Nacht-Backup", "kind": "files", "paths": ["C:\\Daten"], "schedule": "", "keep_daily": 7, "keep_weekly": 4, "keep_monthly": 6,
                                         "enabled": True, "use_snapshot": False, "storage_id": store, "targets": ["all"]})["id"]
    stop(srv)
    jobs, snaps, size = fill(store, plan)
    begun = time.time()
    srv = start_server()
    s = p.Server()
    s.login(password)
    p.step(f"{devices} Geräte, {days} Tage: {jobs} Vorgänge, {snaps} Backups, Datenbank {size >> 20} MiB, Server nach {time.time() - begun:.1f} s bereit")

    out, end = multiprocessing.Queue(), multiprocessing.Event()
    f = multiprocessing.Process(target=fleet, args=(out, end), daemon=True)
    f.start()
    time.sleep(8)
    online = s.get("/api/dashboard")["online"]
    assert online == devices, online
    a = usage(srv.pid)
    time.sleep(12)
    b = usage(srv.pid)
    p.step(f"Alle verbunden, in Ruhe: {(b[0] - a[0]) / 12 * 100:.1f} % eines Kerns, {b[1]} MiB Arbeitsspeicher, {(b[2] - a[2]) / 12 / 1024:.0f} KiB/s auf die Platte")
    show("Seiten in Ruhe", pages(s, 7))

    a, begun = usage(srv.pid), time.time()
    assert s.call("POST", f"/api/plans/{plan}/run")["queued"] == devices
    print()
    p.step(f"{devices} Backups eingereiht in {time.time() - begun:.1f} s")
    ms = {}
    while True:
        assert f.is_alive() and out.empty(), out.get()
        for k, v in pages(s, 1).items():
            ms.setdefault(k, []).extend(v)
        d = s.get("/api/dashboard")
        if not d["running"] + d["queued"]:
            break
        time.sleep(1)
    took, b = time.time() - begun, usage(srv.pid)
    p.step(f"Alle fertig nach {took:.0f} s, {(b[0] - a[0]) / took * 100:.0f} % eines Kerns, {b[1]} MiB Arbeitsspeicher")
    failed = sum(j["status"] != "success" for j in s.get(f"/api/jobs?limit={devices}"))
    assert not failed, f"{failed} Backups gescheitert"
    show("Seiten während der Backups", ms)
    end.set()
    got = out.get(timeout=20)
    assert isinstance(got, list), got
    print(f"\n{'Geräte während der Backups':<50}{'Mitte':>9}{'höchstens':>11}{'Anzahl':>10}")
    for what in dict.fromkeys(g[0] for g in got):
        t = [g[1] * 1000 for g in got if g[0] == what]
        print(f"  {what:<48}{statistics.median(t):>6.0f} ms{max(t):>8.0f} ms{len(t):>10}")
    f.join(10)
    print()
    p.step("Fertig")


resource.setrlimit(resource.RLIMIT_NOFILE, (8192, 8192))
run(main)
