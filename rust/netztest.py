#!/usr/bin/env python3
"""Prüft, was der Rust-Server mit anderen Rechnern spricht: Mail, eigenes
Zertifikat, Update.

  sudo rust/netztest.py ORDNER RUST-SERVER GO-AGENT

Mit diesen Umgebungsvariablen auch Verteilung und Active Directory. Auf den
genannten Rechnern wird dabei ein Agent installiert und wieder entfernt. Für
Windows muss neben GO-AGENT auch GO-AGENT.exe liegen:

  ZIEL_LINUX, ZIEL_WINDOWS   Adressen
  ZIEL_ABSENDER              Adresse dieses Rechners, wie die Ziele sie sehen
  ZIEL_LINUX_KONTO, ZIEL_WINDOWS_KONTO, ZIEL_PASSWORT
  AD_SERVER, AD_DOMAENE, AD_KONTEN   Konten als name=rolle, leer = ohne Rolle

Sonst wie servertest.py.
"""
import base64, email, email.policy, os, shutil, socket, socketserver, ssl, threading

from hilfen import *

PORT = 18446
port(PORT)
mails = []


class Smtp(socketserver.StreamRequestHandler):
    """Mailserver, der alles annimmt und merkt."""

    def handle(self):
        def say(x):
            self.wfile.write(x.encode() + b"\r\n")

        say("220 test")
        while line := self.rfile.readline().decode().strip():
            if line.startswith("DATA"):
                say("354 los")
                data = b""
                while (x := self.rfile.readline()) != b".\r\n":
                    data += x
                mails.append(email.message_from_bytes(data, policy=email.policy.default))
            say("221 ende" if line.startswith("QUIT") else "250 gut")
            if line.startswith("QUIT"):
                return


def mail(subject):
    """Wartet auf eine Nachricht mit diesem Betreff und liefert den Text."""
    return p.until("Mail " + subject, lambda: next((m.get_content() for m in mails if subject in m["Subject"]), None))


def openssl(*args):
    return p.sh("openssl", *args, cwd=root)


def make_pfx():
    """Stamm- und Zwischenstelle und ein Serverzertifikat, als PFX alt und neu verschlüsselt."""
    with open(root + "/ca.cnf", "w") as f:
        f.write("[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n[web]\nbasicConstraints=CA:FALSE\nauthorityKeyIdentifier=keyid\nkeyUsage=digitalSignature\n"
                "extendedKeyUsage=serverAuth\nsubjectAltName=DNS:backup.firma.example,DNS:*.lab.example\n"
                "[client]\nextendedKeyUsage=clientAuth\nsubjectAltName=DNS:backup.firma.example\n")
    signer = None
    for name, ext, kind in (("root", "ca", "rsa:2048"), ("mitte", "ca", "rsa:2048"), ("web", "web", "ec"), ("client", "client", "rsa:2048")):
        key = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256"] if kind == "ec" else ["-newkey", kind]
        openssl("req", *key, "-nodes", "-keyout", name + ".key", "-out", name + ".csr", "-subj", "/CN=Test " + name)
        by = ["-CA", signer + ".pem", "-CAkey", signer + ".key", "-CAcreateserial"] if signer else ["-signkey", name + ".key"]
        openssl("x509", "-req", "-in", name + ".csr", "-out", name + ".pem", "-days", "30", "-extfile", "ca.cnf", "-extensions", ext, *by)
        if ext == "ca":
            signer = name
    with open(root + "/kette.pem", "w") as f:
        f.writelines(open(f"{root}/{x}.pem").read() for x in ("root", "mitte"))
    out = {}
    for name, cert, extra in (("neu", "web", []), ("alt", "web", ["-legacy"]), ("client", "client", [])):
        openssl("pkcs12", "-export", "-inkey", cert + ".key", "-in", cert + ".pem", "-certfile", "kette.pem", "-out", name + ".pfx",
                "-passout", "pass:geheim", *extra)
        with open(f"{root}/{name}.pfx", "rb") as f:
            out[name] = base64.b64encode(f.read()).decode()
    return out


def served(name):
    """Kette, die der Server für diesen Namen vorlegt: (geprüft gegen die Teststelle, Fingerabdruck)."""
    c = ssl.create_default_context(cafile=root + "/root.pem")
    try:
        with socket.create_connection(("127.0.0.1", PORT), 10) as t, c.wrap_socket(t, server_hostname=name):
            return True
    except ssl.SSLCertVerificationError:
        return False


def certificates(s):
    pfx = make_pfx()
    url = "/api/settings/web-certificate"
    new = {"host": "backup.firma.example", "password": "geheim", "pfx": pfx["neu"]}
    assert s.get(url) == {} and not served("backup.firma.example")
    for change, text in (({"password": "falsch"}, "PFX konnte nicht"), ({"host": "anders.firma.example"}, "SAN"), ({"host": "backup"}, "DNS-Namen"),
                         ({"pfx": pfx["client"]}, "Serverauthentifizierung")):
        assert text in refused(400, s, "POST", url, {**new, **change}), change
    info = s.call("POST", url, {**new, "preview": True})
    assert info["intermediates"] == 1 and info["names"][0] == "backup.firma.example", info
    assert s.get(url) == {}
    for kind in ("alt", "neu"):
        assert s.call("POST", url, {**new, "pfx": pfx[kind]})["fingerprint"] == info["fingerprint"]
        assert served("backup.firma.example") and not served("x.lab.example")
    refused(400, s, "PUT", "/api/settings", {"public_url": "nix"})
    p.step("Eigenes Zertifikat: falsche abgelehnt, richtige gelten nur für ihren Namen")


def main():
    smtp = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Smtp)
    threading.Thread(target=smtp.serve_forever, daemon=True).start()
    p.make_data()
    program = root + "/app/bastion-server"
    os.makedirs(root + "/app")
    shutil.copy(server, program)
    for name, src in (("linux-amd64/bastion-agent", go_agent), ("windows-amd64/bastion-agent.exe", go_agent + ".exe")):
        if os.path.exists(src):
            os.makedirs(f"{p.DATA}/agents/{os.path.dirname(name)}")
            shutil.copy(src, f"{p.DATA}/agents/{name}")
    srv = start_server(program)
    password = p.first_password()
    s = p.setup(password)
    sender = os.environ.get("ZIEL_ABSENDER")
    if sender:
        s.call("PUT", "/api/settings", {"public_url": f"https://{sender}:{PORT}"})
    s.call("PUT", "/api/settings", {"smtp_host": "127.0.0.1", "smtp_port": str(smtp.server_address[1]), "smtp_from": "Bastion Büro <bastion@firma.example>",
                                    "notify_to": "a@firma.example, b@firma.example"})
    s.call("POST", "/api/settings/test-mail")
    assert "funktioniert" in mail("[Bastion] Test") and len(mails[0]["To"].addresses) == 2
    s.call("POST", "/api/users", {"name": "zweiter", "password": "Zweites-Passwort", "role": "admin"})

    certificates(s)
    stop(srv)
    srv = start_server(program)
    s = p.Server()
    s.login(password)
    assert served("backup.firma.example")
    s.call("DELETE", "/api/settings/web-certificate")
    assert not served("backup.firma.example")

    # Ein Export, der scheitert, meldet sich per Mail
    enroll(s)
    agent = start_agent()
    a = s.agent()["id"]
    r = s.call("POST", "/api/plans", {"name": "Test", "kind": "files", "paths": ["/gibt/es/nicht"], "enabled": True, "targets": ["agent:" + a]})
    s.call("POST", f"/api/plans/{r['id']}/run")
    text = mail("[Bastion] Fehler: Backup auf")
    assert "Protokoll:" in text and "/#/jobs/" in text, text
    stop(agent)
    p.step("Mail bei Test und Fehler")

    s.call("POST", "/api/credentials", {"name": "x", "kind": "ssh", "username": "u", "secret": "geheim"})
    x = s.get("/api/credentials")
    assert len(x) == 1 and "secret" not in x[0], x
    refused(400, s, "POST", "/api/credentials", {"name": "x", "kind": "telnet", "username": "u", "secret": "g"})
    refused(400, s, "POST", "/api/discover/scan", {"cidr": "10.0.0.0/8"})
    found = s.call("POST", "/api/discover/scan", {"cidr": "127.0.0.1/32"})
    assert found and found[0]["ssh"], found
    s.call("DELETE", f"/api/credentials/{x[0]['id']}")
    ask = {"role": "linux", "targets": ["127.0.0.1"], "user": "gibt-es-nicht", "password": "geheim"}
    assert "127.0.0.1: " in refused(400, s, "POST", "/api/rollouts/connect", ask)
    for bad in ({"role": "x"}, {"targets": [" "]}, {"user": ""}, {"password": ""}):
        refused(400, s, "POST", "/api/rollouts/connect", {**ask, **bad})
    assert s.get("/api/rollouts") == s.get("/api/credentials") == [], "Fehlversuch hinterließ Daten"
    p.step("Zugangsdaten, Netzsuche und Verbinden")

    if sender:
        targets(s)
    if os.environ.get("AD_SERVER"):
        directory(s)

    # Update aus einem Release-Ordner
    rel = f"{root}/release/linux-amd64"
    os.makedirs(rel)
    for src, name in ((server, "bastion-server"), (go_agent, "bastion-agent")):
        shutil.copy(src, f"{rel}/{name}")
    with open(rel + "/VERSION", "w") as f:
        f.write("9.9.9\n")
    out = p.sh(program, "update", "-from", root + "/release", "-data", p.DATA, "-exe", program, "-no-restart")
    assert "Server-Programm ersetzt" in out and os.path.exists(program + ".old"), out
    stop(srv)
    srv = start_server(program)
    s = p.Server()
    s.login(password)
    assert any(b["version"] == "9.9.9" for b in s.get("/api/install-info")["binaries"])
    assert stop(srv) == 0
    p.step("Update eingespielt. Fertig, alles bestanden")


def targets(s):
    env = os.environ
    made = {}
    for kind, name in (("ssh", "LINUX"), ("windows", "WINDOWS")):
        if not env.get("ZIEL_" + name):
            continue
        for good, secret in ((False, "falsch"), (True, env["ZIEL_PASSWORT"])):
            s.call("POST", "/api/credentials", {"name": f"{kind} {good}", "kind": kind, "username": env[f"ZIEL_{name}_KONTO"], "secret": secret})
            made[kind, good] = next(c["id"] for c in s.get("/api/credentials") if c["name"] == f"{kind} {good}")
    for kind, name, method in (("ssh", "LINUX", "auto"), ("windows", "WINDOWS", "auto")):
        if (kind, True) not in made:
            continue
        target = env["ZIEL_" + name]
        ask = {"targets": [target], "method": method, "unverified": kind == "windows"}
        if kind == "windows":
            x = s.call("POST", "/api/rollouts/check", {"targets": [target], "cred_id": made[kind, True]})[0]
            assert not x["ok"] and "Zertifikat ignorieren" in x["steps"][-1]["detail"], x
            s.call("POST", "/api/rollouts", {"targets": [target], "cred_id": made[kind, True]})
            r = p.until("Ablehnung", lambda: next((r for r in s.get("/api/rollouts") if r["target"] == target and r["status"] == "failed"), None))
            assert r["untrusted"] and r["method"] == "auto", r
            s.call("DELETE", f"/api/rollouts/{r['id']}")
        x = s.call("POST", "/api/rollouts/check", {**ask, "cred_id": made[kind, False]})[0]
        assert not x["ok"] and "falsch" in x["steps"][-1]["detail"], x
        x = s.call("POST", "/api/rollouts/check", {**ask, "cred_id": made[kind, True]})[0]
        print("   ", *(f"{y['name']}: {y['detail']}" for y in x["steps"]), sep="\n    ")
        assert x["ok"], x
        s.call("POST", "/api/rollouts", {**ask, "cred_id": made[kind, True], "group": "Verteilt"})
        r = p.until("Verteilung", lambda: next((r for r in s.get("/api/rollouts") if r["target"] == target and r["status"] in ("done", "failed")), None), 120)
        assert r["status"] == "done", r
        a = p.until("Agent online", lambda: next((a for a in s.get("/api/agents") if a["id"] == r["agent_id"] and a["online"]), None))
        assert a["group"] == "Verteilt", a
        p.step(f"{name}: geprüft und Agent verteilt ({a['hostname']}, {a['os']})")
        s.call("POST", f"/api/agents/{a['id']}/uninstall")
        p.until("deinstalliert", lambda: all(j["status"] == "success" for j in s.get("/api/jobs?agent=" + a["id"]) if j["type"] == "uninstall"), 60)
    # Ein Rechner, den es nicht gibt, kommt später noch einmal dran
    s.call("POST", "/api/rollouts", {"targets": ["192.0.2.1"], "cred_id": next(iter(made.values()))})
    r = p.until("Warten", lambda: next((r for r in s.get("/api/rollouts") if r["target"] == "192.0.2.1" and r["status"] == "waiting"), None))
    assert "neuer Versuch um" in r["message"], r


def directory(s):
    env = os.environ
    pw = env["ZIEL_PASSWORT"]
    s.call("PUT", "/api/settings", {"ad_server": env["AD_SERVER"], "ad_domain": env["AD_DOMAENE"], "ad_group_super": "Bastion-Superadmins",
                                    "ad_group_admin": "Bastion-Admins", "ad_group_restore": "Bastion-Restore"})
    text = refused(400, s, "POST", "/api/settings/test-directory", {"name": "x", "password": "y"})
    assert "Fingerabdruck " in text, text
    refused(503, p.Server(), "POST", "/api/login", {"name": "x", "password": "y"})
    s.call("PUT", "/api/settings", {"ldap_fingerprints": text.split("Fingerabdruck ")[1][:64]})
    for x in env["AD_KONTEN"].split(","):
        name, role = x.split("=")
        login = {"name": name, "password": pw}
        if role:
            assert s.call("POST", "/api/settings/test-directory", login)["role"] == role, name
            u = p.Server()
            u.call("POST", "/api/login", login)
            me = u.get("/api/me")
            assert (me["role"], me["source"], me["name"]) == (role, "ad", f"{name}@{env['AD_DOMAENE']}"), me
        else:
            refused(403, p.Server(), "POST", "/api/login", login)
        refused(401, p.Server(), "POST", "/api/login", {"name": name, "password": "falsch"})
        refused(401, p.Server(), "POST", "/api/login", {"name": name, "password": ""})
    name = env["AD_KONTEN"].split("=")[0]
    s.call("POST", "/api/credentials", {"name": "AD", "kind": "windows", "username": f"{name}@{env['AD_DOMAENE']}", "secret": pw})
    cred = next(c["id"] for c in s.get("/api/credentials") if c["name"] == "AD")
    hosts = s.call("POST", "/api/discover/ldap", {"server": env["AD_SERVER"], "tls": True, "cred_id": cred})
    assert len(hosts) > 1 and all(h["name"] for h in hosts), hosts
    print("    Rechner in der Domäne:", len(hosts))
    p.step("Active Directory: Rollen stimmen, falsche Passwörter abgelehnt")


run(main)
