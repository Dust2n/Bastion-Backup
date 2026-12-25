#!/usr/bin/env python3
"""Prüft das Server-Update über die Weboberfläche mit fertigen Paketen.

  sudo rust/updatetest.py PAKET.deb [NEUERES.deb]

Installiert und entfernt den Bastion-Server. Nur für Wegwerf-Systeme, auf
denen noch keiner ist. Ohne neueres Paket wird dieselbe Version noch einmal
eingespielt.
"""
import hashlib, os, shutil, sqlite3, subprocess, sys, tempfile, time, urllib.error, urllib.request

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../tools"))
import praxistest as p


def variant(deb, work, name, change):
    """Das Paket mit einer Änderung, die `change` im entpackten Ordner macht."""
    d = f"{work}/{name}"
    p.sh("dpkg-deb", "-R", deb, d)
    change(d)
    p.sh("dpkg-deb", "-Zgzip", "--root-owner-group", "--build", d, d + ".deb")
    return d + ".deb"


def control(field, value):
    def change(d):
        with open(d + "/DEBIAN/control") as f:
            lines = [f"{field}: {value}\n" if x.startswith(field + ":") else x for x in f]
        with open(d + "/DEBIAN/control", "w") as f:
            f.writelines(lines)
    return change


def main(deb, newer=None):
    if os.path.exists("/opt/bastion-server") or os.path.exists(p.DATA):
        raise SystemExit("Hier ist schon ein Bastion-Server. Der Test ist nur für Wegwerf-Systeme.")
    work = tempfile.mkdtemp(prefix="updatetest-", dir="/var/tmp")
    first = p.install(deb)
    password = p.first_password()
    s = p.Server()
    s.login(password)
    s.call("PUT", "/api/settings", {"public_url": "https://alt.example:8443"})
    state = lambda: s.get("/api/server-update")
    assert (state()["obstacle"], state()["version"]) == (None, first), state()
    p.step(f"Server {first} installiert")

    def send(path):
        with open(path, "rb") as f:
            data = f.read()
        req = urllib.request.Request(p.BASE + "/api/server-update", method="POST", data=data, headers={"X-Bastion": "1"})
        try:
            s.web.open(req, timeout=120).read()
        except urllib.error.HTTPError as e:
            return e.read().decode()
        assert state()["uploaded"]["sha256"] == hashlib.sha256(data).hexdigest()

    with open(work + "/text.deb", "w") as f:
        f.write("kein Paket")
    with open(deb, "rb") as f, open(work + "/halb.deb", "wb") as g:
        g.write(f.read()[:os.path.getsize(deb) // 2])
    for file, why in ((work + "/text.deb", "kein Debian-Paket"), (work + "/halb.deb", "unvollständig"),
                      (variant(deb, work, "fremd", control("Package", "anderes")), "anderes"),
                      (variant(deb, work, "arch", control("Architecture", "s390x")), "s390x"),
                      (variant(deb, work, "aelter", control("Version", "0.0.1")), "älter")):
        answer = send(file)
        assert answer and why in answer, (file, answer)
        assert not state()["uploaded"], "Abgelehntes Paket liegt bereit"
    p.step("Kein Paket, halbes, fremdes, falsche Prozessorart, ältere Version: alles abgelehnt")

    def install():
        """Startet das Update und wartet auf seinen Ausgang."""
        sha = state()["uploaded"]["sha256"]
        s.call("POST", "/api/server-update/install", {"sha256": sha})

        def done():
            try:
                x = state()
            except (SystemExit, OSError):
                return None  # startet gerade neu
            return x["last"] if x["last"] and not x["running"] else None
        return p.until("Update fertig", done, 420)

    # Startet nicht und beschädigt vorher noch die Datenbank
    def broken(d):
        control("Version", first + ".kaputt")(d)
        with open(d + "/opt/bastion-server/bastion-server", "w") as f:
            f.write(f"#!/bin/sh\necho kaputt > {p.DATA}/bastion.db\nrm -rf {p.DATA}/keys\nexit 1\n")
    before = {f: open(f"{p.DATA}/{f}", "rb").read() for f in ("keys/repo.key", "keys/vault.key", "tls/key.pem")}
    with open("/etc/default/bastion-server", "a") as f:
        f.write("# eigene Zeile\n")
    assert not send(variant(deb, work, "kaputt", broken))
    last = install()
    assert not last["ok"] and f"Version {first} läuft wieder" in last["message"], last
    assert p.sh("dpkg-query", "-W", "-f", "${Status} ${Version}", "bastion-server") == f"install ok installed {first}"
    assert before == {f: open(f"{p.DATA}/{f}", "rb").read() for f in before}, "Schlüssel verändert"
    assert s.get("/api/settings")["public_url"] == "https://alt.example:8443"
    # Bis auf die eigenen Einstellungen ist jede Datei wieder die alte
    changed = [x.split()[-1] for x in p.sh("dpkg", "--verify", "bastion-server").splitlines()]
    assert set(changed) <= {"/etc/default/bastion-server"}, changed
    p.step("Neue Version startet nicht: alte läuft wieder, Datenbank, Schlüssel und Einstellungen sind da")

    assert not send(newer or deb)
    begun = time.time()
    last = install()
    version = p.sh("dpkg-deb", "-f", newer or deb, "Version").strip()
    assert last["ok"] and (last["from"], last["to"]) == (first, version), last
    assert s.get("/api/me")["version"] == version and not state()["uploaded"]
    assert s.get("/api/settings")["public_url"] == "https://alt.example:8443"
    with open("/etc/default/bastion-server") as f:
        assert "# eigene Zeile" in f.read(), "Eigene Einstellungen verloren"
    for name in ("", "/vorher", "/vorher.deb"):
        assert os.stat(p.DATA + "/update" + name).st_uid == 0
    assert os.stat(p.DATA + "/update").st_mode & 0o777 == 0o700
    p.step(f"Auf {version} aktualisiert in {time.time() - begun:.0f} s, noch angemeldet, Einstellungen da")

    # Solange etwas läuft, geht es nicht los
    assert not send(newer or deb)
    db = sqlite3.connect(p.DATA + "/bastion.db", timeout=20)
    with db:
        n = db.execute("INSERT INTO jobs(agent_id,type,status,created) VALUES('x','backup','running',?)", (int(time.time()),)).lastrowid
    db.close()
    req = urllib.request.Request(p.BASE + "/api/server-update/install", method="POST", headers={"X-Bastion": "1"},
                                 data=('{"sha256":"%s"}' % state()["uploaded"]["sha256"]).encode())
    try:
        s.web.open(req, timeout=30)
        raise SystemExit("FEHLER: Update trotz laufendem Auftrag")
    except urllib.error.HTTPError as e:
        assert e.code == 409, e.code
    s.call("DELETE", "/api/server-update")
    assert not state()["uploaded"] and n
    p.step("Kein Update, solange ein Backup läuft")

    p.sh("apt-get", "purge", "-y", "-qq", "bastion-server")
    shutil.rmtree(p.DATA)
    shutil.rmtree(work)
    p.step("Fertig, alles bestanden")


if __name__ == "__main__":
    if os.geteuid() or len(sys.argv) not in (2, 3):
        raise SystemExit(__doc__)
    main(*sys.argv[1:])
