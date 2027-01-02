#!/usr/bin/env python3
"""Prüft, was der Rust-Server mit fertigen Sicherungen macht: blättern,
herunterladen, exportieren, importieren, verschieben, Server-Sicherung.

  sudo rust/dateitest.py ORDNER RUST-SERVER GO-AGENT GO-SERVER

Der Go-Server ist die Gegenprobe: Er nimmt Dateien des Rust-Servers an und
umgekehrt. Sonst wie servertest.py.
"""
import base64, hashlib, io, json, os, subprocess, time, urllib.error, urllib.parse, urllib.request, zipfile

from hilfen import *

port(18444)
KEY = "Passwort für den Export"
HEAD = {"X-Bastion-Passphrase": base64.b64encode(KEY.encode()).decode()}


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


def fetch(s, path):
    """Lädt eine Datei und liefert auch ihren Namen."""
    with s.web.open(p.BASE + path, timeout=60) as r:
        name = r.headers["Content-Disposition"].split("''")[-1]
        return urllib.parse.unquote(name), r.read()


def send(s, query, data, code=200, head=HEAD):
    req = urllib.request.Request(p.BASE + "/api/import-file" + query, method="POST", headers={"X-Bastion": "1", **head}, data=data)
    try:
        with s.web.open(req, timeout=60) as r:
            got, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        got, text = e.code, e.read().decode()
    assert got == code, f"import{query}: {got} statt {code}: {text}"
    return json.loads(text) if got == 200 else text


def zipped(s, snap, path=""):
    name, data = fetch(s, f"/api/snapshots/{snap}/download?vol={p.SRC}&path={urllib.parse.quote(path)}")
    z = zipfile.ZipFile(io.BytesIO(data))
    assert z.testzip() is None
    return name, {n: hashlib.sha256(z.read(n)).hexdigest() for n in z.namelist()}


def new_server(name, program):
    """Leerer Server auf dem anderen Port."""
    p.DATA = f"{root}/{name}"
    x = start_server(program)
    s = p.Server()
    s.login(p.first_password())
    return x, s


def main():
    p.make_data()
    with open(p.SRC + "/loch", "wb") as f:
        f.truncate(3 << 20)
    srv = start_server()
    password = p.first_password()
    s = p.setup(password)
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    enroll(s)
    agent = start_agent()
    a = s.agent()["id"]
    plan = {"name": "Test", "kind": "files", "paths": [p.SRC], "enabled": True, "storage_id": store, "targets": ["agent:" + a]}
    plan_id = s.call("POST", "/api/plans", plan)["id"]
    want, tree1, snap = files(p.SRC), p.tree(p.SRC), s.backup(plan_id)
    p.step("Sicherung fertig")

    of = f"/api/snapshots/{snap}"
    top = s.get(f"{of}/ls?vol={p.SRC}")
    names = [e["name"] for e in top["entries"]]
    assert names == ["leerer Ordner", "ordner", "Umlaute äöü", "klein.txt", "leer", "loch", "nur-root", "verweis"], names
    page = s.get(f"{of}/ls?vol={p.SRC}&path=ordner&offset=3&limit=5")
    assert (page["total"], len(page["entries"]), page["entries"][0]["path"]) == (503, 5, "ordner/002.txt"), page
    refused(404, s, "GET", f"{of}/ls?vol={p.SRC}&path=nix")
    refused(400, s, "GET", f"{of}/ls?vol=X:")
    found = s.get(f"{of}/search?vol={p.SRC}&q=gr%C3%BCSSE")["total"], s.get(f"{of}/search?vol={p.SRC}&q=1%3F%3F.txt")["total"]
    assert found == (0, 100), found
    assert s.get(f"{of}/search?vol={p.SRC}&q=GR%C3%9C")["entries"][0]["path"] == "Umlaute äöü/Grüße.txt"
    for f in ("Umlaute äöü/Grüße.txt", "ordner/tief/gross.bin", "ordner/hardlink.txt", "leer"):
        name, data = fetch(s, f"{of}/download?vol={p.SRC}&path={urllib.parse.quote(f)}")
        assert (name, hashlib.sha256(data).hexdigest()) == (os.path.basename(f), want[f]), f
    assert zipped(s, snap) == ("volume.zip", want)
    name, got = zipped(s, snap, "ordner/tief")
    assert name == "tief.zip" and got == {k.removeprefix("ordner/"): v for k, v in want.items() if k.startswith("ordner/tief/")}
    p.step("Geblättert, gesucht, einzelne Dateien und Ordner heruntergeladen")

    for bad in ({"passphrase": "kurz"}, {}, {"passphrase": KEY, "open": True}):
        refused(400, s, "POST", f"{of}/export", bad)
    offen = fetch(s, s.call("POST", f"{of}/export", {"open": True})["url"])[1]
    with open(f"{root}/offen.bastion", "wb") as f:
        f.write(offen)
    p.sh(go_agent, "check-file", f"{root}/offen.bastion")
    url = s.call("POST", f"{of}/export", {"passphrase": KEY})["url"]
    name, export = fetch(s, url)
    # Größe vorab, und nach einem Abbruch geht es an jeder Stelle mit derselben Datei weiter
    def part(start, **head):
        req = urllib.request.Request(p.BASE + url, headers={"Range": f"bytes={start}-", **head})
        with s.web.open(req, timeout=60) as r:
            return r.status, r.headers, r.read()
    status, head, again = part(0)
    tag, size = head["ETag"], len(export)
    assert (status, head["Content-Length"], again == export) == (206, str(size), True), (status, head)
    for start in (1, 99, size // 3, size // 2, size - 1):
        status, head, rest = part(start, **{"If-Range": tag})
        assert (status, head["Content-Range"]) == (206, f"bytes {start}-{size - 1}/{size}"), head
        assert rest == export[start:], start
    assert part(5, **{"If-Range": '"andere"'})[::2] == (200, export)
    s.call("POST", "/api/users", {"name": "fremd", "password": p.PASS, "role": "restore"})
    other = p.Server()
    other.call("POST", "/api/login", {"name": "fremd", "password": p.PASS})
    refused(404, other, "GET", url)
    refused(404, s, "GET", "/api/exports/unbekannt")
    assert name.endswith(".bastion"), name
    file = f"{root}/{name}"
    r = s.call("POST", f"{of}/export", {"passphrase": KEY, "folder": root})
    job(s, "success", r["job_id"])
    refused(409, s, "POST", f"{of}/export", {"passphrase": KEY, "folder": root})
    p.sh(go_agent, "check-file", file, env={**os.environ, "BASTION_FILE_PASSPHRASE": KEY})
    send(s, "?check", export[:100000], 400)  # schon vorhanden
    p.step(f"Exportiert ({len(export) >> 20} MiB), der Go-Agent hat die Datei geprüft")

    # Beide Server nehmen die Datei des anderen an
    home, port_a = p.DATA, 18444
    port(18445)
    other, g = new_server("go", go_server)
    send(g, "", export)
    assert zipped(g, snap)[1] == want
    url = g.call("POST", f"/api/snapshots/{snap}/export", {"passphrase": KEY})["url"]
    from_go = fetch(g, url)[1]
    stop(other)
    other, r = new_server("neu", server)
    send(r, "?check", from_go, 400, {"X-Bastion-Passphrase": base64.b64encode(b"falsches Passwort").decode()})
    assert send(r, "?check", from_go[:100000])["snapshot_id"] == snap
    assert send(r, "?check", offen[:100000], head={"X-Bastion-Passphrase": ""})["snapshot_id"] == snap
    assert "unvollständig" in send(r, "", from_go[:-1000], 400)
    assert r.get("/api/snapshots") == []
    j = send(r, "", from_go)["job_id"]
    job(r, "success", j)
    send(r, "", from_go, 400)
    assert zipped(r, snap)[1] == want
    job(r, "success", r.call("POST", f"/api/snapshots/{snap}/verify")["job_id"])
    assert "Speicherziele" in r.get("/api/manual")["html"]
    stop(other)
    p.DATA = home
    port(port_a)
    p.step("Go-Server und Rust-Server nehmen die Exporte des anderen an, abgeschnittene Datei abgelehnt")

    # Umziehen
    refused(409, s, "DELETE", f"/api/storages/{store}")
    second = s.call("POST", "/api/storages", {"name": "Zwei", "kind": "local", "path": root + "/speicher2"})["id"]
    r = s.call("PUT", f"/api/plans/{plan_id}", {**plan, "storage_id": second, "move": 1})
    assert "move_job" not in r
    job(s, "success", s.call("POST", f"/api/plans/{plan_id}/move")["job_id"])
    s.call("DELETE", f"/api/storages/{store}")
    p.until("Speicherort weg", lambda: len(s.get("/api/storages")) == 2)
    s.restore(snap, tree1, "zurück")
    p.step("Sicherungen verschoben, alter Speicherort entfernt, zurückgespielt")

    # Server verloren: aus dem Speicherort neu aufsetzen
    refused(500, s, "POST", "/api/server-backup/run")
    refused(400, s, "PUT", "/api/server-backup", {"passphrase": "kurz"})
    refused(400, s, "PUT", "/api/server-backup", {"time": "25:00"})
    s.call("PUT", "/api/server-backup", {"passphrase": KEY, "time": "2:15"})
    assert s.call("POST", "/api/server-backup/run")["offsite"] and s.get("/api/server-backup")["last"]["ok"]
    time.sleep(1.1)
    with open(p.SRC + "/danach.txt", "w") as f:
        f.write("nach der Server-Sicherung")
    tree2, later = p.tree(p.SRC), s.backup(plan_id)
    token = "test-token-1234567890"
    s.call("PUT", "/api/settings", {"monitor_token": token})
    refused(401, p.Server(), "GET", "/api/monitor")
    m = p.Server().call("GET", "/api/monitor", head={"Authorization": "Bearer monitor:" + token})
    assert m["agents"][0]["last_status"] == "success" and m["last_server_backup"], m
    assert s.get("/api/server/metrics")["samples"][0]["ram_total_bytes"] > 0
    csv = fetch_csv(s)
    assert csv.startswith("\ufeffZeit;Auftrag;") and len(csv.splitlines()) == 2 and csv.count(";") >= 88, csv
    stop(srv)
    env = {**os.environ, "BASTION_RESTORE_PASSPHRASE": KEY}
    for name, program in (("aus-rust", go_server), ("ersatz", server)):
        p.sh(program, "restore", "-from", root + "/speicher2", "-data", f"{root}/{name}", env=env)
    again = subprocess.run([server, "restore", "-from", root + "/speicher2", "-data", root + "/ersatz"], env=env, capture_output=True, text=True)
    assert again.returncode and "-force" in again.stderr, again
    p.DATA = root + "/ersatz"
    srv = start_server()
    s = p.Server()
    s.login(password)
    s.agent()
    p.until("neuere Sicherung übernommen", lambda: later in [x["id"] for x in s.get("/api/snapshots")])
    s.restore(later, tree2, "zurück2")
    # Der laufende Server schriebe sonst in die beiseite gelegte Datenbank weiter
    cmd = [server, "restore", "-force", "-from", root + "/speicher2", "-data", p.DATA]
    busy = subprocess.run(cmd, env=env, capture_output=True, text=True)
    assert busy.returncode and "läuft noch" in busy.stderr, busy
    assert not [f for f in os.listdir(p.DATA) if "before-restore" in f] and s.get("/api/snapshots")
    p.step("Server aus dem Speicherort neu aufgesetzt, Agent verbunden, neuere Sicherung übernommen")

    # Neu installierter Rechner übernimmt die Geschichte des alten
    stop(agent)
    enroll(s, "agent-neu")
    agent = start_agent("agent-neu")
    n = p.until("Hinweis", lambda: s.get("/api/identity-notices"))[0]
    assert (n["kind"], n["other"]["id"], n["other"]["snapshots"]) == ("replaces", a, 2), n
    s.call("POST", f"/api/agents/{n['id']}/merge")
    assert {x["agent_id"] for x in s.get("/api/snapshots")} == {n["id"]} and s.get("/api/identity-notices") == []
    assert next(x["plan"] for x in s.get("/api/plans"))["targets"] == ["agent:" + n["id"]]
    s.backup(plan_id)
    assert stop(srv) == 0
    p.step("Neuer Agent hat Sicherungen und Plan übernommen. Fertig, alles bestanden")


def fetch_csv(s):
    return s.call("GET", "/api/restores.csv", raw=True).decode()


run(main)
