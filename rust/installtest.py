#!/usr/bin/env python3
"""Installiert den Agent mehrmals: am selben Server, nach neuem Zertifikat und
an einem neu aufgesetzten Server mit derselben Adresse.

  sudo rust/installtest.py ORDNER SERVER AGENT

Richtet den Agent wirklich ein und entfernt ihn wieder. Deshalb läuft er nur
auf einem System ohne Agent.
"""
import json, os, shutil
from hilfen import *

CONFIG = "/etc/bastion/agent.json"
port(18475)


def install(s):
    t = s.call("POST", "/api/tokens", {"label": "Test", "days": 1, "uses": 1})
    cmd = t["commands"]["linux"].split()
    finger = cmd[cmd.index("--fingerprint") + 1].rstrip(";'")
    return again("install", "--server", p.BASE, "--token", t["token"], "--fingerprint", finger)


def again(*cmd):
    p.sh(go_agent, *cmd)
    return cmd, json.load(open(CONFIG))["agent_id"]


def online(s, id):
    p.until("Agent verbunden", lambda: any(a["id"] == id and a["online"] for a in s.get("/api/agents")), 40)


def main():
    srv = start_server()
    password = p.first_password()
    s = p.setup(password)
    first = install(s)[1]
    online(s, first)
    assert install(s)[1] == first
    p.step("Gleicher Server: Der Zugang bleibt")

    stop(srv)
    shutil.rmtree(p.DATA + "/tls")
    srv = start_server()
    s = p.Server()
    s.login(password)
    cmd, id = install(s)
    assert id == first
    online(s, first)
    stop(srv)
    assert again(*cmd)[1] == first
    p.step("Neues Zertifikat: gleicher Agent, wieder verbunden. Auch ein ausgeschalteter Server ändert nichts")

    shutil.rmtree(p.DATA)
    start_server()
    s = p.setup(p.first_password())
    new = install(s)[1]
    assert new != first
    online(s, new)
    p.step("Neu aufgesetzter Server: Der Agent meldet sich neu an")
    p.step("Fertig, alles bestanden")


assert not os.path.exists(CONFIG), "Auf diesem System ist schon ein Agent"
try:
    run(main)
finally:
    subprocess.run(["/opt/bastion/bastion-agent", "uninstall"])
    for d in ("/etc/bastion", "/var/lib/bastion", "/opt/bastion"):
        shutil.rmtree(d, ignore_errors=True)
