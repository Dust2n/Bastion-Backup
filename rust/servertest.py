#!/usr/bin/env python3
"""Prüft den Rust-Server mit einem unveränderten Go-Agent.

  sudo rust/servertest.py ORDNER RUST-SERVER GO-AGENT [GO-SERVER]

ORDNER darf es noch nicht geben. Der Test legt darin alles an und beendet
nur Programme, die er selbst gestartet hat. Mit GO-SERVER öffnet danach auch
der Go-Server denselben Datenordner und umgekehrt.
"""
import json, os, signal, subprocess, sys, time, urllib.error, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "tools"))
import praxistest as p

root, server, go_agent = map(os.path.abspath, sys.argv[1:4])
go_server = os.path.abspath(sys.argv[4]) if len(sys.argv) > 4 else None
os.makedirs(root)
PORT = 18443
p.BASE, p.WORK, p.DATA = f"https://127.0.0.1:{PORT}", root, root + "/server"
p.SRC, p.STORE = root + "/daten", root + "/speicher"
running = []


def start(name, *cmd, **env):
    log = open(f"{root}/{name}.log", "a")
    x = subprocess.Popen(cmd, stdout=log, stderr=log, env={**os.environ, **env})
    running.append(x)
    return x


def stop(x, sig=signal.SIGTERM):
    x.send_signal(sig)
    running.remove(x)
    return x.wait(20)


def start_server(program=server):
    return start("server", program, "-data", p.DATA, "-listen", f":{PORT}")


def start_agent():
    return start("agent", go_agent, "run", BASTION_HOME=root + "/agent")


def refused(code, s, method, path, body=None, head=None):
    """Die Anfrage muss mit diesem Code scheitern. Liefert den Text."""
    req = urllib.request.Request(p.BASE + path, method=method, headers={"X-Bastion": "1", **(head or {})},
                                 data=None if method == "GET" else json.dumps(body or {}).encode())
    try:
        s.web.open(req, timeout=30)
    except urllib.error.HTTPError as e:
        text = e.read().decode()
        assert e.code == code, f"{method} {path}: {e.code} statt {code}: {text}"
        return text
    raise SystemExit(f"FEHLER: {method} {path} wurde nicht abgelehnt")


def job(s, want, id, seconds=90):
    j = p.until(f"Auftrag {id} {want}", lambda: (j := s.get(f"/api/jobs/{id}"))["status"] in ("success", "failed", "canceled") and j, seconds)
    assert j["status"] == want, f"{j['status']} statt {want}: {j['message']}\n{j['log']}"
    return j


def newest(s):
    return max(s.get("/api/snapshots"), key=lambda x: x["time"])["id"]


def main():
    p.make_data()
    srv = start_server()
    password = p.first_password()
    s = p.setup(password)
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    p.step("Server gestartet, angemeldet, Speicherort angelegt")

    nobody = p.Server()
    refused(401, nobody, "GET", "/api/agents")
    refused(401, nobody, "POST", "/api/login", {"name": "admin", "password": "falsch"})
    refused(401, nobody, "POST", "/api/agent/poll")
    refused(403, s, "POST", "/api/tokens", head={"X-Bastion": "0"})
    refused(501, s, "GET", "/api/vmware")
    refused(403, s, "GET", "/dl/agents/..%2Fkeys/repo.key")
    refused(403, s, "GET", "/dl/agents/%2e%2e/keys/repo.key")
    assert b"/ext/main.js" in s.call("GET", "/", raw=True)
    p.step("Ohne Anmeldung kein Zugriff, Oberfläche wird ausgeliefert")

    t = s.call("POST", "/api/tokens", {"label": "Test", "days": 1, "uses": 1})
    cmd = t["commands"]["linux"].split()
    fingerprint = cmd[cmd.index("--fingerprint") + 1].rstrip(";")
    enroll = [go_agent, "enroll", "--server", p.BASE, "--token", t["token"], "--fingerprint", fingerprint]
    p.sh(*enroll, env={**os.environ, "BASTION_HOME": root + "/agent"})
    again = subprocess.run(enroll, capture_output=True, text=True, env={**os.environ, "BASTION_HOME": root + "/agent2"})
    assert again.returncode, "Einmal-Code ging zweimal"
    agent = start_agent()
    a = s.agent()
    p.step(f"Go-Agent {a['version']} angebunden")

    folder = s.get(f"/api/agents/{a['id']}/browse?path={p.SRC}")
    assert {e["name"] for e in folder["entries"]} >= {"ordner", "verweis", "klein.txt"}, folder
    plan = {"name": "Test", "kind": "files", "paths": [p.SRC], "schedule": "0 3 * * *", "keep_last": 9, "enabled": True,
            "use_snapshot": False, "storage_id": store, "targets": ["agent:" + a["id"]]}
    refused(400, s, "POST", "/api/plans", {**plan, "schedule": "0 25 * * *"})
    plan_id = s.call("POST", "/api/plans", plan)["id"]
    want1, snap1 = p.tree(p.SRC), s.backup(plan_id)
    p.step("Ordner durchsucht, erste Sicherung fertig")

    with open(p.SRC + "/klein.txt", "w") as f:
        f.write("neuer Inhalt")
    os.remove(p.SRC + "/ordner/001.txt")
    os.rename(p.SRC + "/ordner/002.txt", p.SRC + "/ordner/umbenannt.txt")
    time.sleep(1.1)  # Zeitpunkte sind auf die Sekunde genau
    want2, snap2 = p.tree(p.SRC), s.backup(plan_id)
    rows = {x["id"]: x for x in s.get("/api/snapshots")}
    assert rows[snap2]["new_bytes"] < rows[snap1]["new_bytes"] / 20, rows
    s.restore(snap1, want1, "zurück1")
    s.restore(snap2, want2, "zurück2")
    job(s, "success", s.call("POST", f"/api/snapshots/{snap2}/verify")["job_id"])
    assert len(s.get("/api/restores")) == 2
    p.step("Zweite Sicherung überträgt nur Änderungen, beide kommen unverändert zurück, Prüfung bestanden")

    # Ein gekipptes Byte: finden, kennzeichnen und mit der nächsten Sicherung heilen
    packs = [os.path.join(d, f) for d, _, fs in os.walk(p.STORE + "/packs") for f in fs if f.endswith(".pack")]
    pack = max(packs, key=os.path.getsize)
    with open(pack, "r+b") as f:
        f.seek(os.path.getsize(pack) // 2)
        old = f.read(1)
        f.seek(-1, os.SEEK_CUR)
        f.write(bytes([old[0] ^ 1]))
    s.call("POST", "/api/maintenance/scrub")
    p.until("Schaden gefunden", lambda: next((x for x in s.get("/api/audit") if x["action"] == "scrub" and " 1 fehlerhaft" in x["detail"]), None))
    bad = [x for x in s.get("/api/snapshots") if x["verified"] and not x["verify_ok"]]
    assert snap2 in [x["id"] for x in bad], "beschädigte Sicherung nicht gekennzeichnet"
    time.sleep(1.1)
    healed = s.backup(plan_id)
    job(s, "success", s.call("POST", f"/api/snapshots/{healed}/verify")["job_id"])
    job(s, "success", s.call("POST", f"/api/snapshots/{snap2}/verify")["job_id"])
    s.restore(healed, want2, "zurück3")
    p.step("Beschädigter Block gefunden, die nächste Sicherung hat ihn ersetzt")

    # Abbrechen und Ausfälle, gebremst auf 2 MiB/s
    big = p.SRC + "/zufall.bin"
    s.call("PUT", f"/api/plans/{plan_id}", {**plan, "bandwidth_kbps": 2048})

    def begin():
        # Schon übertragene Blöcke kämen kein zweites Mal
        with open(big, "wb") as f:
            f.write(os.urandom(30 << 20))
        s.call("POST", f"/api/plans/{plan_id}/run")
        n = p.until("Sicherung läuft", lambda: next((j["id"] for j in s.get("/api/jobs?status=running")), None), 10)
        time.sleep(2)
        return n

    n = begin()
    s.call("POST", f"/api/jobs/{n}/cancel")
    job(s, "canceled", n)
    p.step("Laufende Sicherung abgebrochen")

    n = begin()
    stop(agent, signal.SIGKILL)
    agent = start_agent()
    j = job(s, "failed", n)
    assert "neu gestartet" in j["message"], j["message"]
    again = next(j for j in s.get("/api/jobs?status=queued") if j["retry_of"] == n)
    assert again["not_before"] > time.time() + 200, again
    s.call("POST", f"/api/jobs/{again['id']}/cancel")
    p.step("Agent mitten in der Sicherung abgeschossen, Wiederholung ist eingeplant")

    s.call("PUT", f"/api/plans/{plan_id}", {**plan, "bandwidth_kbps": 6144})
    n = begin()
    assert stop(srv, signal.SIGKILL) == -signal.SIGKILL
    srv = start_server()
    s = p.Server()
    s.login(password)
    job(s, "success", n)
    want3, snap3 = p.tree(p.SRC), newest(s)
    s.restore(snap3, want3, "zurück4")
    p.step("Server mitten in der Sicherung abgeschossen, der Agent macht danach weiter")

    # Löschen nur zu zweit, danach räumt die Bereinigung auf
    refused(409, s, "DELETE", f"/api/snapshots/{snap3}")
    os.remove(big)
    s.call("POST", "/api/users", {"name": "zweite", "password": p.PASS, "role": "admin"})
    time.sleep(1.1)
    s.call("POST", "/api/deletion-requests", {"snapshot_id": snap3})
    ask = s.get("/api/deletion-requests")[0]["id"]
    refused(403, s, "POST", f"/api/deletion-requests/{ask}/approve")
    other = p.Server()
    other.call("POST", "/api/login", {"name": "zweite", "password": p.PASS})
    other.call("POST", f"/api/deletion-requests/{ask}/approve")
    assert snap3 not in [x["id"] for x in s.get("/api/snapshots")]
    s.call("POST", "/api/maintenance/gc")
    note = p.until("Bereinigung", lambda: next((x["detail"] for x in s.get("/api/audit") if x["action"] == "gc"), None))
    assert note.startswith("1 Backups entfernt") and "Fehler" not in note, note
    s.call("POST", "/api/maintenance/scrub")
    note = p.until("Integritätsprüfung", lambda: next((x["detail"] for x in s.get("/api/audit") if x["action"] == "scrub" and " 0 fehlerhaft" in x["detail"]), None))
    p.step(f"Gelöscht nach Freigabe durch zweite Person. {note}")

    for page in ("dashboard", "stats?days=30", "agents?health=1", f"agents/{a['id']}", "plan-machines", "plans", "storages", "tokens",
                 "install-info", "settings", "settings/web-certificate", "server-backup", "rescue-status", "users", "audit",
                 "deletion-requests", f"snapshots/{snap1}", "jobs?status=failed&limit=300"):
        s.get("/api/" + page)
    p.step("Alle Seiten der Oberfläche bekommen ihre Daten")

    if go_server:
        assert stop(srv) == 0, "Rust-Server endet mit Fehler"
        srv = start_server(go_server)
        s = p.Server()
        s.login(password)
        s.agent()
        s.restore(snap1, want1, "zurück5")
        want4, snap4 = p.tree(p.SRC), s.backup(plan_id)
        p.step("Go-Server hat den Datenordner übernommen, zurückgespielt und gesichert")
        stop(srv)
        srv = start_server()
        s = p.Server()
        s.login(password)
        s.agent()
        s.restore(snap4, want4, "zurück6")
        job(s, "success", s.call("POST", f"/api/snapshots/{snap4}/verify")["job_id"])
        p.step("Rust-Server hat ihn zurückbekommen und spielt die Sicherung des Go-Servers zurück")

    begun = time.time()
    assert stop(srv) == 0, "Server endet mit Fehler"
    assert time.time() - begun < 5, "Server beendet sich zu langsam"
    p.step("Fertig, alles bestanden")


try:
    main()
finally:
    for x in running:
        x.kill()
