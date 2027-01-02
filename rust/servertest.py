#!/usr/bin/env python3
"""Prüft Server und Agent zusammen, den Agent aus Go oder aus Rust.

  sudo rust/servertest.py ORDNER RUST-SERVER AGENT [GO-SERVER]

ORDNER darf es noch nicht geben. Der Test legt darin alles an und beendet
nur Programme, die er selbst gestartet hat. Mit GO-SERVER öffnet danach auch
der Go-Server denselben Datenordner und umgekehrt.
"""
import email.policy, io, json, os, shutil, signal, socketserver, sqlite3, subprocess, threading, time, zipfile

from hilfen import *

port(18443)


def newest(s):
    return max(s.get("/api/snapshots"), key=lambda x: x["time"])["id"]


def sql(query, *args):
    db = sqlite3.connect(p.DATA + "/bastion.db", timeout=20)
    with db:
        rows = db.execute(query, args).fetchall()
    db.close()
    return rows


class Mail(socketserver.StreamRequestHandler):
    """Nimmt E-Mails an und merkt sie sich."""
    got = []

    def handle(self):
        say = lambda text: self.wfile.write(text.encode() + b"\r\n")
        say("220 test")
        while line := self.rfile.readline():
            word = line.split()[0].upper() if line.split() else b""
            if word == b"DATA":
                say("354 weiter")
                lines = list(iter(self.rfile.readline, b".\r\n"))
                m = email.message_from_bytes(b"".join(lines), policy=email.policy.default)
                self.got.append((m["Subject"], m.get_content()))
            say("221 Ende" if word == b"QUIT" else "250 ok")
            if word == b"QUIT":
                return


def diagnose(s, a):
    """Die Diagnosedaten sind vollständig und verraten keine Geheimnisse."""
    monitor, share = "geheimer-monitor-code", "geheimes-freigabe-passwort"
    s.call("PUT", "/api/settings", {"monitor_token": monitor})
    sql("INSERT INTO jobs(id,agent_id,plan_id,type,status,params,message,log,created,created_by) VALUES(7777,?,0,'import_image','failed',?,'ging nicht',?,?,'Erika.Muster')",
        a["id"], json.dumps({"path": "C:\\Users\\paulpanzer\\x", "share_user": "FIRMA\\svc-import", "share_password": share, "then_vm": {"token": share}}),
        "Zeile im Protokoll von erika.muster an heinz@firma.example", int(time.time()))
    refused(401, p.Server(), "POST", "/api/login", {"name": "tippfehler-person", "password": "falsch"})
    begin = time.time()
    z = zipfile.ZipFile(io.BytesIO(s.call("GET", "/api/diagnose", raw=True)))
    assert time.time() - begin < 15, "Diagnosedaten dauern zu lange"
    assert z.testzip() is None
    got = {n: z.read(n).decode(errors="replace") for n in z.namelist()}
    for name in ("LIESMICH.txt", "journal.txt", "kernel.txt", "agents/LIESMICH.txt"):
        assert name in got, sorted(got)
    assert "Bastion-Server läuft" in got["server.log"] or "läuft auf" in got["server.log"], got["server.log"][:500]
    assert a["version"] in got["server.txt"] or "Bastion-Server" in got["server.txt"]
    log = got[f"agents/{a['hostname']}-{a['id'][:8]}.log"]
    assert len(log.splitlines()) >= 1, log
    for name in [n for n in got if n.endswith(".json")]:
        assert "error" not in json.loads(got[name]), (name, got[name][:300])
    assert json.loads(got["systeme.json"])["agents"][0]["id"] == a["id"]
    job = got["vorgaenge/7777-import_image-failed.txt"]
    assert "ging nicht" in job and "Zeile im Protokoll" in job, job
    for secret in (monitor, share, p.first_password(), "erika", "paulpanzer", "svc-import", "heinz", "tippfehler"):
        assert not [n for n, text in got.items() if secret.lower() in (n + text).lower()], f"{secret} in den Diagnosedaten"
    made = next(j for j in json.loads(got["vorgaenge.json"]) if j["id"] == 7777)["created_by"]
    assert made.startswith("Benutzer-") and f"Zeile im Protokoll von {made} an Benutzer-" in job, (made, job)
    assert "admin: login" in got["server.log"]
    refused(401, p.Server(), "GET", "/api/diagnose")
    # Nur lesen und Abgelehntes: Der Test soll die Uhr dieses Rechners nicht verstellen
    c = s.get("/api/clock")
    assert abs(c["now"] - time.time()) < 5 and c["zone"], c
    for bad in ({"servers": ["a b"]}, {"servers": ["a\nFallbackNTP=x"]}, {"zone": "Mond/Krater", "ntp": c.get("ntp", True)}):
        refused(400, s, "PUT", "/api/clock", {"zone": c["zone"], "ntp": c.get("ntp", True), **bad})
    sql("DELETE FROM jobs WHERE id=7777")
    s.call("PUT", "/api/settings", {"monitor_token": ""})
    p.step(f"Diagnosedaten: {len(got)} Dateien, Protokoll des Agents dabei, keine Geheimnisse, Benutzer nur als Platzhalter")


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
    refused(501, s, "GET", "/api/gibt-es-nicht")
    assert s.get("/api/rescue/time")["version"], "Rettungssystem erfährt die Version des Servers nicht"
    refused(403, s, "GET", "/dl/agents/..%2Fkeys/repo.key")
    refused(403, s, "GET", "/dl/agents/%2e%2e/keys/repo.key")
    assert b"/ext/main.js" in s.call("GET", "/", raw=True)
    p.step("Ohne Anmeldung kein Zugriff, Oberfläche wird ausgeliefert")

    cmd = enroll(s)
    again = subprocess.run(cmd, capture_output=True, text=True, env={**os.environ, "BASTION_HOME": root + "/agent2"})
    assert again.returncode, "Einmal-Code ging zweimal"
    agent = start_agent()
    a = s.agent()
    p.step(f"Agent {a['version']} angebunden")

    folder = s.get(f"/api/agents/{a['id']}/browse?path={p.SRC}")
    assert {e["name"] for e in folder["entries"]} >= {"ordner", "verweis", "klein.txt"}, folder
    assert s.call("POST", f"/api/agents/{a['id']}/browse", {"path": p.SRC})["entries"] == folder["entries"]
    refused(403, s, "POST", f"/api/agents/{a['id']}/browse", {"path": p.SRC}, head={"X-Bastion": "0"})
    refused(400, s, "POST", f"/api/agents/{a['id']}/browse", {"path": p.SRC, "share_user": "x", "share_password": "y"})
    diagnose(s, a)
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
    # Notiz schon beim Starten, auch mit Plan, und im Nachhinein
    time.sleep(1.1)
    s.wait_job(s.call("POST", f"/api/agents/{a['id']}/backup", {"plan_id": plan_id, "note": " Vor dem Update "})["job_id"])
    assert [x["note"] for x in s.get("/api/snapshots")] == ["Vor dem Update", "", ""]
    s.call("PUT", f"/api/snapshots/{snap1}/note", {"note": "Erstes <b>Ü</b>"})
    refused(400, s, "PUT", f"/api/snapshots/{snap1}/note", {"note": "x" * 201})
    refused(404, s, "PUT", "/api/snapshots/gibtsnicht/note", {"note": "x"})
    s.call("PUT", f"/api/snapshots/{newest(s)}/note", {"note": ""})
    rows = {x["id"]: x for x in s.get("/api/snapshots")}
    assert s.agent()["last_size"] == rows[newest(s)]["bytes"] > 0, s.agent()
    assert (rows[snap1]["note"], rows[newest(s)]["note"]) == ("Erstes <b>Ü</b>", ""), rows
    assert rows[snap2]["new_bytes"] < rows[snap1]["new_bytes"] / 20, rows
    s.restore(snap1, want1, "zurück1")
    s.restore(snap2, want2, "zurück2")
    job(s, "success", s.call("POST", f"/api/snapshots/{snap2}/verify")["job_id"])
    done = s.get("/api/restores")
    assert len(done) == 2 and all(x["source"] and x["target_host"] and x["report"]["target"] for x in done), done
    assert s.get(f"/api/jobs/{done[0]['job_id']}")["restore"]["id"] == done[0]["id"], "Vorgang ohne Quelle und Ziel"
    # Der Verlauf kommt seitenweise und kennt auch Titel und Namen der Quelle
    page = s.get("/api/jobs?offset=0&limit=2&type=restore_*")
    assert page["total"] == 2 and page["entries"][0]["restore"] == done[0], page
    assert s.get("/api/jobs?offset=0&q=gibtesnicht") == {"total": 0, "entries": []}
    assert s.get("/api/audit?offset=0&limit=1&action=login")["entries"][0]["user"] == "admin"
    p.step("Zweite Sicherung überträgt nur Änderungen, beide kommen unverändert zurück, Prüfung bestanden")

    # Fehlt der Speicherort, scheitert die Prüfung. Über das Backup sagt das nichts
    os.rename(p.STORE, p.STORE + ".weg")
    lost = job(s, "failed", s.call("POST", f"/api/snapshots/{snap2}/verify")["job_id"])
    assert "Speicherort nicht verfügbar" in lost["message"], lost
    s.call("POST", "/api/maintenance/scrub")
    p.until("Speicherort vermisst", lambda: next((x for x in s.get("/api/audit") if x["action"] == "scrub" and "nicht erreichbar" in x["detail"]), None))
    os.rename(p.STORE + ".weg", p.STORE)
    row = next(x for x in s.get("/api/snapshots") if x["id"] == snap2)
    assert row["verified"] and row["verify_ok"], row
    p.step("Speicherort weg: Prüfung gescheitert, Backup nicht als fehlerhaft gekennzeichnet")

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
    # Beim nächsten Durchlauf des Zeitplans ist die nächtliche Prüfung fällig, ein Backup kennt sie noch nicht
    clock = lambda t: time.strftime("%H:%M", time.localtime(time.time() + t))
    for k, v in (("sched_last", int(time.time()) - 600), ("verify_time", clock(-120)), ("verify_until", clock(1800)), ("check_days", 1)):
        sql("INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)", k, str(v))
    sql("DELETE FROM pack_checks")
    sql("UPDATE snapshots SET verified=0 WHERE id=?", healed)
    srv = start_server()
    s = p.Server()
    s.login(password)
    # Noch während des Backups, sonst käme die Prüfung manchmal zuvor
    sql("INSERT INTO jobs(id,agent_id,plan_id,type,params,status,created,started,updated) VALUES(9999,'',0,'restore_files','{}','running',?1,?1,?1)", int(time.time()))
    job(s, "success", n)
    want3, snap3 = p.tree(p.SRC), newest(s)
    s.restore(snap3, want3, "zurück4")
    p.step("Server mitten in der Sicherung abgeschossen, der Agent macht danach weiter")

    night = lambda: next((j for j in s.get("/api/jobs?type=storage_check") if j["created_by"] == "Zeitplan"), None)
    p.until("nächtliche Prüfung wartet", lambda: (j := night()) and "Wartet auf laufende" in j["message"], 60)
    sql("DELETE FROM jobs WHERE id=9999")
    j = job(s, "success", night()["id"])
    assert j["title"] == "Teil des Speichers prüfen" and j["message"].endswith(" geprüft, 0 fehlerhaft"), j
    packs = {f[:-5] for _, _, fs in os.walk(p.STORE + "/packs") for f in fs if f.endswith(".idx") for f in [f[:-4] + ".pack"]}
    assert packs and {x[0] for x in sql("SELECT pack FROM pack_checks")} == packs, packs
    rows = {x["id"]: x for x in s.get("/api/snapshots")}
    assert all(rows[x]["verified"] and rows[x]["verify_ok"] and "alle Daten vorhanden" in rows[x]["verify_msg"] for x in (healed, snap3)), rows
    s.call("PUT", "/api/settings", {"verify_time": "", "verify_until": "", "check_days": ""})
    p.step(f"Nächtliche Prüfung lässt anderen den Vortritt, liest dann jedes Pack: {j['message']}")

    # Löschen nur zu zweit, danach räumt die Bereinigung auf
    # Allein löscht man sofort, die Freigabe greift ab dem zweiten Administrator
    assert (s.get("/api/me")["delete_approval"], s.get("/api/me")["approval_waits"]) == (False, True)
    refused(409, s, "POST", "/api/deletion-requests", {"snapshot_id": snap3})
    os.remove(big)
    s.call("POST", "/api/users", {"name": "zweite", "password": p.PASS, "role": "admin"})
    s.call("POST", "/api/users", {"name": "dritte", "password": p.PASS, "role": "operator"})
    assert s.get("/api/me")["delete_approval"]
    refused(409, s, "DELETE", f"/api/snapshots/{snap3}")
    time.sleep(1.1)
    s.call("POST", "/api/deletion-requests", {"snapshot_id": snap3})
    ask = s.get("/api/deletion-requests")[0]["id"]
    refused(403, s, "POST", f"/api/deletion-requests/{ask}/approve")
    # Nachträglich befördern: gilt erst für spätere Anträge und meldet das Konto ab
    third = p.Server()
    third.call("POST", "/api/login", {"name": "dritte", "password": p.PASS})
    ids = {x["name"]: x["id"] for x in s.get("/api/users")}
    refused(403, third, "PUT", f"/api/users/{ids['dritte']}", {"role": "super"})
    refused(400, s, "PUT", f"/api/users/{ids['admin']}", {"role": "viewer"})
    refused(400, s, "PUT", f"/api/users/{ids['dritte']}", {"role": "chef"})
    s.call("PUT", f"/api/users/{ids['dritte']}", {"role": "admin"})
    refused(401, third, "GET", "/api/me")
    third.call("POST", "/api/login", {"name": "dritte", "password": p.PASS})
    refused(403, third, "PUT", f"/api/users/{ids['zweite']}", {"role": "viewer"})
    assert "erst seit dem Antrag" in refused(403, third, "POST", f"/api/deletion-requests/{ask}/approve")
    # Herabstufen und wieder befördern umgeht das nicht
    for role in ("viewer", "super"):
        s.call("PUT", f"/api/users/{ids['dritte']}", {"role": role})
    third.call("POST", "/api/login", {"name": "dritte", "password": p.PASS})
    refused(403, third, "POST", f"/api/deletion-requests/{ask}/approve")
    s.call("DELETE", f"/api/users/{ids['dritte']}")
    other = p.Server()
    other.call("POST", "/api/login", {"name": "zweite", "password": p.PASS})
    other.call("POST", f"/api/deletion-requests/{ask}/approve")
    assert snap3 not in [x["id"] for x in s.get("/api/snapshots")]
    s.call("POST", "/api/maintenance/gc")
    note = p.until("Bereinigung", lambda: next((x["detail"] for x in s.get("/api/audit") if x["action"] == "gc" and x["user"] == "admin"), None))
    assert note.startswith("1 Backups entfernt") and "Fehler" not in note and " 0 B freigegeben" not in note, note
    s.call("POST", "/api/maintenance/scrub")
    note = p.until("Integritätsprüfung", lambda: next((x["detail"] for x in s.get("/api/audit") if x["action"] == "scrub" and x["detail"].endswith(" 0 fehlerhaft")), None))
    # Beides steht mit Ergebnis bei den Aktivitäten
    for typ, end in (("storage_clean", "1 Backups entfernt"), ("storage_check", "0 fehlerhaft")):
        j = p.until(typ, lambda: next((j for j in s.get(f"/api/jobs?type={typ}") if j["status"] != "running"), None))
        assert j["status"] == "success" and end in j["message"] and j["created_by"] == "admin", j
    p.step(f"Gelöscht nach Freigabe durch zweite Person. {note}")
    # Wieder allein: sofort löschen, ohne Antrag
    s.call("PUT", f"/api/users/{ids['zweite']}", {"role": "viewer"})
    extra = s.backup(plan_id)
    # Die Uhr ging inzwischen eine Woche vor: Nach der Uhrzeit ist die Frist vorbei, sie gilt aber weiter
    week = 7 * 86400
    stop(srv)
    clock = json.loads(sql("SELECT value FROM settings WHERE key='lock_clock'")[0][0])
    assert abs(clock["at"] - time.time()) < 60 and not clock["ahead"], clock
    sql("UPDATE settings SET value=? WHERE key='lock_clock'", json.dumps({**clock, "at": clock["at"] - week, "ahead": week}))
    sql("UPDATE snapshots SET locked_until=? WHERE id=?", int(time.time()) - 86400, extra)
    srv = start_server()
    p.until("Server läuft wieder", lambda: s.get("/api/me"))
    assert "gegen Löschen gesperrt" in refused(409, s, "DELETE", f"/api/snapshots/{extra}")
    shown = next(x["locked_until"] for x in s.get("/api/snapshots") if x["id"] == extra)
    assert abs(shown - time.time() - week + 86400) < 60, shown
    sql("UPDATE snapshots SET locked_until=? WHERE id=?", int(time.time()) - week - 60, extra)
    s.call("DELETE", f"/api/snapshots/{extra}")
    p.step("Sperrfrist hält, obwohl die Uhr eine Woche vorgestellt wurde")
    assert extra not in [x["id"] for x in s.get("/api/snapshots")]
    # Danach lässt sich auch der Speicherort entfernen, ohne vorher zu bereinigen
    away = root + "/speicher-weg"
    store = s.call("POST", "/api/storages", {"name": "Weg", "kind": "local", "path": away})["id"]
    old = next(x["plan"] for x in s.get("/api/plans") if x["plan"]["id"] == plan_id)
    moved = s.call("POST", "/api/plans", {**old, "id": 0, "name": "Weg", "storage_id": store})["id"]
    extra = s.backup(moved)
    text = refused(409, s, "DELETE", f"/api/storages/{store}")
    assert "(Aufträge: 1, Backups: 1)" in text, text
    s.call("DELETE", f"/api/plans/{moved}")
    assert "(Backups: 1)" in refused(409, s, "DELETE", f"/api/storages/{store}")
    s.call("DELETE", f"/api/snapshots/{extra}")
    s.call("DELETE", f"/api/storages/{store}")
    assert os.listdir(away + "/snapshots") == [] and os.listdir(away + "/packs")
    s.call("PUT", f"/api/users/{ids['zweite']}", {"role": "admin"})
    p.step("Rollen geändert, als einziger Administrator direkt gelöscht, Speicherort entfernt")

    # Sicherung aus dem Rettungssystem, hier nur gespielt
    login = nobody.call("POST", "/api/rescue/login", {"name": "admin", "password": password, "backup": True})
    me = {"Authorization": f"Bearer session:{login['token']}"}
    machine = {"hostname": "nackt", "os": "linux", "os_version": "Debian", "arch": "amd64", "macs": [], "layout": {}}
    refused(401, nobody, "POST", "/api/rescue/backup", machine)
    refused(400, nobody, "POST", "/api/rescue/backup", {**machine, "os": "dos"}, me)
    refused(409, nobody, "POST", "/api/rescue/backup", {**machine, "agent_id": "x" * 32}, me)
    b = nobody.call("POST", "/api/rescue/backup", machine, me)
    refused(409, nobody, "POST", "/api/rescue/backup", {**machine, "agent_id": b["agent_id"]}, me)
    tok, own = {"Authorization": f"Bearer backup:{b['token']}"}, f"/api/agent/jobs/{b['job_id']}"
    assert nobody.call("POST", "/api/agent/chunks/missing", {"ids": []}, tok)["bundles"]
    assert "Bündel" in refused(400, nobody, "POST", "/api/agent/chunks/bundle", {"kein": "Bündel" * 20}, tok)
    assert not nobody.call("POST", own + "/progress", {"percent": 5}, tok).get("cancel")
    refused(403, nobody, "POST", f"/api/agent/jobs/{b['job_id'] - 1}/progress", {}, tok)
    refused(403, nobody, "POST", "/api/agent/poll", {}, tok)
    refused(401, nobody, "GET", f"/api/agent/snapshots/{snap1}", None, tok)
    refused(401, nobody, "GET", "/api/agents", None, tok)
    s.call("POST", f"/api/jobs/{b['job_id']}/cancel")
    assert nobody.call("POST", own + "/progress", {"percent": 6}, tok)["cancel"], "Abbruch kommt nicht an"
    refused(401, nobody, "POST", "/api/agent/chunks/missing", {"ids": []}, tok)
    refused(401, nobody, "POST", "/api/agent/chunks/bundle", {}, tok)
    nobody.call("POST", own + "/result", {"success": False, "message": "abgebrochen"}, tok)
    refused(401, nobody, "POST", own + "/progress", {}, tok)
    assert s.get(f"/api/jobs/{b['job_id']}")["status"] == "canceled"
    refused(409, s, "POST", f"/api/jobs/{b['job_id']}/retry")
    new = next(x for x in s.get("/api/agents") if x["id"] == b["agent_id"])
    assert (new["hostname"], new["online"], new["imported"]) == ("nackt", False, True), new
    b = nobody.call("POST", "/api/rescue/backup", {**machine, "agent_id": a["id"]}, me)
    stop(agent)
    agent = start_agent()
    s.agent()
    time.sleep(1)
    assert s.get(f"/api/jobs/{b['job_id']}")["status"] == "running", "Der Agent hat den fremden Auftrag beendet"
    nobody.call("POST", f"/api/agent/jobs/{b['job_id']}/result", {"success": False, "message": "Ende"}, {"Authorization": f"Bearer backup:{b['token']}"})
    p.step("Sicherung aus dem Rettungssystem: eigener Eintrag, Zugang gilt nur für diesen Auftrag, Abbruch kommt an")

    # Gespeichert, aber ein Dienst war nicht bereit: später noch einmal, dann ist Schluss
    stop(agent)
    with open(root + "/agent/agent.json") as f:
        cfg = json.load(f)
    me = {"Authorization": f"Bearer agent:{cfg['agent_id']}:{cfg['secret']}"}
    info = {k: a[k] for k in ("hostname", "os", "os_version", "arch", "version")}

    def played(id):
        got = nobody.call("POST", "/api/agent/poll", info, me)
        assert got and got["id"] == id, (id, got)
        nobody.call("POST", "/api/agent/snapshots", {"id": f"gespielt{id}", "hostname": a["hostname"], "os": "linux", "volumes": [{"key": "C:", "tree": []}]}, me, raw=True)
        nobody.call("POST", f"/api/agent/jobs/{id}/result", {"success": True, "message": "fertig", "again": True}, me, raw=True)
        assert s.get(f"/api/jobs/{id}")["status"] == "success"
        return next((j for j in s.get("/api/jobs?status=queued") if j["retry_of"] == id), None)

    s.call("POST", f"/api/plans/{plan_id}/run")
    again = played(next(j["id"] for j in s.get("/api/jobs?status=queued") if j["plan_id"] == plan_id))
    assert again["not_before"] > time.time() + 1700 and "nicht bereit" in again["message"], again
    sql("UPDATE jobs SET not_before=1 WHERE id=?", again["id"])
    assert not played(again["id"]), "mehr Wiederholungen als eingestellt"
    sql("UPDATE snapshots SET deleted=1 WHERE id LIKE 'gespielt%'")
    # Die Antwort mit einer Wiederherstellung geht verloren: Der Agent bekommt sie noch einmal
    sql("INSERT INTO jobs(id,agent_id,type,status,params,created) VALUES(99999,?,'restore_image','queued','{}',?)", a["id"], int(time.time()))
    for _ in range(2):
        assert nobody.call("POST", "/api/agent/poll", info, me)["id"] == 99999
    nobody.call("POST", "/api/agent/jobs/99999/progress", {"message": "Lade"}, me)
    nobody.call("POST", "/api/agent/poll", info, me, raw=True)
    assert s.get("/api/jobs/99999")["status"] == "running", "begonnene Wiederherstellung noch einmal vergeben"
    nobody.call("POST", "/api/agent/jobs/99999/result", {"success": False, "message": "Ende"}, me, raw=True)
    sql("DELETE FROM jobs WHERE id=99999")
    agent = start_agent()
    p.step("Dienst beim Backup nicht bereit: eine Wiederholung nach einer halben Stunde")

    # Laptop: lange ohne Verbindung ist kein Fehler, erst nach der Frist
    day, token = 86400, "geheim-geheim-geheim"
    refused(400, s, "PUT", "/api/settings", {"laptop_days": "0"})
    refused(400, s, "PATCH", f"/api/agents/{a['id']}", {"machine_type": "toaster"})
    s.call("PUT", "/api/settings", {"monitor_token": token})
    s.call("PATCH", f"/api/agents/{a['id']}", {"machine_type": "laptop"})
    row = lambda: next(x for x in s.get("/api/agents") if x["id"] == a["id"])
    stale = lambda: [x["id"] for x in s.get("/api/dashboard")["problems"]]
    alarm = lambda: nobody.call("GET", "/api/monitor", None, {"Authorization": "Bearer monitor:" + token})["problems"]
    failed = lambda: s.get("/api/dashboard")["failed24"]
    newest_failed = sql("SELECT MAX(finished) FROM jobs WHERE type='backup' AND status='failed'")[0][0]
    assert s.get("/api/dashboard")["last_failed"] == newest_failed

    def away(days, backup):
        """So lange her sind letzte Meldung und letztes Backup."""
        sql("UPDATE agents SET last_seen=? WHERE id=?", int(time.time() - days * day), a["id"])
        sql("UPDATE snapshots SET time=? WHERE agent_id=? AND deleted=0", int(time.time() - backup * day), a["id"])

    times = sql("SELECT id,time FROM snapshots")
    s.call("PUT", f"/api/plans/{plan_id}", {**plan, "bandwidth_kbps": 2048})
    before, n = failed(), begin()
    stop(agent, signal.SIGKILL)
    agent = start_agent()
    j = job(s, "canceled", n)
    assert "nachgeholt" in j["message"] and failed() == before, j["message"]
    again = next(j for j in s.get("/api/jobs?status=queued") if j["retry_of"] == n)
    s.call("POST", f"/api/jobs/{again['id']}/cancel")
    os.remove(big)
    stop(agent)

    away(5, 5)
    r = row()
    assert (r["laptop"], r["online"], r["away"]) == (True, False, True), r
    assert a["id"] not in stale() and not [x for x in alarm() if x.startswith(a["hostname"] + ":")], alarm()
    s.call("PUT", f"/api/plans/{plan_id}", plan)
    assert s.call("POST", f"/api/plans/{plan_id}/run")["queued"] == 1
    n = next(j["id"] for j in s.get("/api/jobs?status=queued") if j["agent_id"] == a["id"])
    sql("UPDATE jobs SET created=created-? WHERE id=?", 5 * day, n)

    away(20, 20)
    assert row()["away"] is False and a["id"] not in stale()
    assert f"{a['hostname']}: seit 20 Tagen nicht verbunden" in alarm(), alarm()

    # Der Zeitplan holt die Meldung von 08:00 Uhr nach und räumt Wartendes ab
    post = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Mail)
    threading.Thread(target=post.serve_forever, daemon=True).start()
    s.call("PUT", "/api/settings", {"smtp_host": "127.0.0.1", "smtp_port": str(post.server_address[1]),
                                    "smtp_from": "a@firma.example", "notify_to": "b@firma.example"})
    stop(srv)
    key = p.DATA + "/tls/key.pem"
    old = subprocess.run(["openssl", "pkey", "-in", key, "-traditional"], capture_output=True, text=True, check=True).stdout
    assert old.startswith("-----BEGIN EC PRIVATE KEY"), old[:40]
    with open(key, "w") as f:
        f.write(old)
    sql("INSERT INTO settings(key,value) VALUES('sched_last',?1) ON CONFLICT(key) DO UPDATE SET value=?1", str(int(time.time()) - day))
    srv = start_server()
    s = p.Server()
    s.login(password)
    # Mit einem Schlüssel im Format von Go: Der Befehl entsteht, und curl nimmt den Prüfwert an
    load = s.call("POST", "/api/tokens", {"label": "Test", "days": 1, "uses": 1})["commands"]["linux"]
    pin = load.split('--pinnedpubkey "')[1].split('"')[0]
    # In jeder Shell ruft der Befehl dasselbe auf und räumt danach auf
    fake = root + "/shell"
    os.makedirs(fake + "/tmp")
    for name, text in (("curl", 'for o; do last=$o; done; echo "echo agent \\"\\$@\\"" > "$last"'), ("sudo", 'exec "$@"')):
        with open(f"{fake}/{name}", "w") as f:
            f.write("#!/bin/sh\n" + text + "\n")
        os.chmod(f"{fake}/{name}", 0o755)
    env = {**os.environ, "PATH": fake + ":" + os.environ["PATH"], "TMPDIR": fake + "/tmp", "HOME": fake}
    for shell in filter(shutil.which, ("sh", "bash", "zsh", "fish")):
        out = subprocess.run([shell, "-c", load], capture_output=True, text=True, env=env)
        assert out.stdout.startswith("agent install --server https://") and not os.listdir(fake + "/tmp"), (shell, load, out)
    got = lambda pin: subprocess.run(["curl", "-fsSk", "--pinnedpubkey", pin, p.BASE, "-o", "/dev/null"], capture_output=True).returncode
    assert (got(pin), got("sha256//" + "A" * 43 + "=")) == (0, 90), load
    subject, text = p.until("E-Mail", lambda: next((m for m in Mail.got if "Laptop" in m[0]), None), 45)
    assert "1 Laptop nicht verbunden" in subject and "ohne aktuelles" not in subject, subject
    assert f"- {a['hostname']}: zuletzt online" in text, text
    p.until("Zeitplan fertig", lambda: int(sql("SELECT value FROM settings WHERE key='sched_last'")[0][0]) > time.time() - 60)
    assert s.get(f"/api/jobs/{n}")["status"] == "queued", "Das Backup des Laptops ist verfallen"
    s.call("PUT", "/api/settings", {"smtp_host": ""})
    post.shutdown()

    s.call("PUT", "/api/settings", {"laptop_days": "30"})
    assert row()["away"] is True and not [x for x in alarm() if x.startswith(a["hostname"] + ":")], alarm()
    s.call("PUT", "/api/settings", {"laptop_days": ""})

    # Ein anderer Rechner wird wie bisher gleich gemeldet
    s.call("PATCH", f"/api/agents/{a['id']}", {"machine_type": "pc"})
    assert row()["laptop"] is False and a["id"] in stale()
    s.call("PATCH", f"/api/agents/{a['id']}", {"machine_type": "laptop"})
    agent = start_agent()
    job(s, "success", n)
    for id, at in times:
        sql("UPDATE snapshots SET time=? WHERE id=?", at, id)
    assert row()["online"] and not row()["away"]
    s.call("PATCH", f"/api/agents/{a['id']}", {"machine_type": ""})
    p.step("Laptop: unterwegs keine Meldung, nach der Frist schon, das Backup holt er beim Verbinden nach")

    hw = s.get(f"/api/agents/{a['id']}")["hardware"]
    # In einer VM meldet der Agent deren Hypervisor
    assert row()["physical"] == (not hw.get("virtual")), hw
    s.call("PATCH", f"/api/agents/{a['id']}", {"machine_type": "vm"})
    assert row()["physical"] is False
    s.call("PATCH", f"/api/agents/{a['id']}", {"machine_type": ""})
    assert hw["memory"] > 1 << 28 and hw["threads"] == os.cpu_count(), hw
    for page in ("dashboard", "stats?days=30", "agents?health=1", f"agents/{a['id']}", "plan-machines", "plans", "storages", "tokens",
                 "install-info", "settings", "settings/web-certificate", "server-backup", "identity-notices", "server/metrics", "manual", "rescue-status", "server-update", "users", "audit",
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


run(main)
