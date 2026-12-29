#!/usr/bin/env python3
"""Ein ESXi-Host fällt aus und kommt wieder, die Anzeige muss folgen.

  rust/esxausfalltest.py ORDNER SERVER AGENT BENUTZER PASSWORTDATEI HOST

Ausgeschaltet und wieder gestartet wird der Host von Hand, wenn das Skript
darum bittet.
"""
import time

from hilfen import *

port(18465)
user, password, host = sys.argv[4], open(sys.argv[5]).read().strip(), sys.argv[6]


def main():
    start_server()
    s = p.setup(p.first_password())
    r = s.call("POST", "/api/vmware", {"name": host, "host": host, "user": user, "password": password, "proxy": ""})
    job(s, "success", r["job_id"])
    seen = next(x for x in s.get("/api/identity-notices") if x["kind"] == "vmware_cert")["thumbprint"]
    job(s, "success", s.call("POST", f"/api/vmware/{r['id']}/confirm", {"thumbprint": seen})["job_id"])
    online = lambda: s.get("/api/vmware")[0]["online"]
    p.until("Host online", online, 60)
    p.step("Host eingebunden und online")
    for ask, want in (("Host jetzt ausschalten", False), ("Host jetzt einschalten", True)):
        print(ask, flush=True)
        begun = time.time()
        p.until(ask, lambda: online() == want, 900)
        p.step(f"{'Online' if want else 'Offline'} erkannt, {time.time() - begun:.0f} s nach der Aufforderung")
        for _ in range(12 if not want else 1):
            assert online() == want, "Anzeige springt zurück"
            time.sleep(5)


run(main)
