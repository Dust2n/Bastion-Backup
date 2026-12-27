#!/usr/bin/env python3
"""Misst, wie schnell neue Daten über ein Netz mit 1 Gbit/s zum Server kommen.

  sudo rust/ladetest.py ORDNER SERVER AGENT [VERZÖGERUNG]

ORDNER am besten im Arbeitsspeicher, dann misst der Test nicht die Platte.
Er braucht 5 GB und `tc`. VERZÖGERUNG ist die Laufzeit hin und zurück, ohne
Angabe 1ms. Alles läuft in einem eigenen Netz ohne Verbindung nach außen.
"""
import random, sys, time

delay = float(sys.argv.pop(4).removesuffix("ms")) if len(sys.argv) > 4 else 1.0

from hilfen import *

PORT = 18493
port(PORT)
p.BASE = f"https://10.9.1.1:{PORT}"


def network():
    """Der Agent steckt hinter einer gedrosselten Leitung."""
    os.unshare(os.CLONE_NEWNET)
    x = subprocess.Popen(["unshare", "-n", "sleep", "3600"])
    running.append(x)
    time.sleep(0.5)
    far = ["nsenter", "-t", str(x.pid), "-n"]
    p.sh("ip", "link", "set", "lo", "up")
    p.sh("ip", "link", "add", "nah", "type", "veth", "peer", "name", "fern", "netns", str(x.pid))
    for cmd, dev, ip in (([], "nah", "10.9.1.1/24"), (far, "fern", "10.9.1.2/24")):
        p.sh(*cmd, "ip", "addr", "add", ip, "dev", dev)
        p.sh(*cmd, "ip", "link", "set", dev, "up")
        p.sh(*cmd, "tc", "qdisc", "add", "dev", dev, "root", "netem", "delay", f"{delay / 2}ms", "rate", "1gbit", "limit", "5000")
    return far


def data():
    """Zur Hälfte Zufall, damit sich die Daten etwa so verdichten wie echte."""
    r = random.Random(1)
    mixed = lambda n: r.randbytes(n // 2) + b"bastion " * (n // 16)
    for i in range(40000):
        dir = f"{root}/klein/{i // 200}"
        os.makedirs(dir, exist_ok=True)
        with open(f"{dir}/{i}", "wb") as f:
            f.write(mixed(r.randrange(5000, 25000)))
    os.makedirs(root + "/gross")
    for i in range(6):
        with open(f"{root}/gross/{i}", "wb") as f:
            for _ in range(200):
                f.write(mixed(1 << 20))


def main():
    far = network()
    data()
    srv = start_server()
    s = p.setup(p.first_password())
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    start("agent", *far, go_agent, "run", BASTION_HOME=root + "/agent")
    a = s.agent()["id"]
    for name in ("klein", "gross"):
        plan = {"name": name, "kind": "files", "paths": [f"{root}/{name}"], "storage_id": store, "targets": ["agent:" + a], "enabled": True}
        id = s.call("POST", "/api/plans", plan)["id"]
        t = time.monotonic()
        s.call("POST", f"/api/plans/{id}/run")
        n = p.until("Auftrag", lambda: next((j["id"] for j in s.get("/api/jobs") if j["plan_id"] == id), None))
        while (j := s.get(f"/api/jobs/{n}"))["status"] in ("queued", "running"):
            time.sleep(0.1)
        t = time.monotonic() - t
        assert j["status"] == "success", j["message"]
        p.step(f"{name}: {j['bytes'] / t / 1e6:.0f} MB/s ({t:.1f} s, {j['message']})")
    ticks = sum(map(int, open(f"/proc/{srv.pid}/stat").read().split()[13:15]))
    p.step(f"Rechenzeit des Servers: {ticks / os.sysconf('SC_CLK_TCK'):.1f} s")


run(main)
