#!/usr/bin/env python3
"""Zieht eine VM zwischen zwei echten ESXi-Hosts um, der Auftrag muss mitgehen.

  rust/umzugtest.py ORDNER SERVER AGENT BENUTZER PASSWORTDATEI HOST1=DATASTORE HOST2=DATASTORE

Ohne vCenter gibt es kein vMotion. Deshalb entsteht die VM auf dem zweiten
Host mit derselben Kennung neu und wird auf dem ersten gelöscht. Für Bastion
sieht das genauso aus. Beide VMs verschwinden am Ende wieder.
"""
import uuid

from esx import Esx
from hilfen import *

port(18464)
user, password = sys.argv[4], open(sys.argv[5]).read().strip()
places = [x.split("=") for x in sys.argv[6:8]]
NAME, UUID = "bastion-umzug", str(uuid.uuid4())


def create(esx, store):
    device = '<deviceChange><operation>add</operation>{}<device xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="{}"><key>{}</key>{}</device></deviceChange>'
    disk = '<backing xsi:type="VirtualDiskFlatVer2BackingInfo"><fileName></fileName><diskMode>persistent</diskMode><thinProvisioned>true</thinProvisioned></backing><controllerKey>-1</controllerKey><unitNumber>0</unitNumber><capacityInKB>65536</capacityInKB>'
    spec = (f"<name>{NAME}</name><uuid>{UUID}</uuid><guestId>otherLinux64Guest</guestId><files><vmPathName>[{store}]</vmPathName></files><numCPUs>1</numCPUs><memoryMB>256</memoryMB>"
            + device.format("", "ParaVirtualSCSIController", -1, "<busNumber>0</busNumber><sharedBus>noSharing</sharedBus>")
            + device.format("<fileOperation>create</fileOperation>", "VirtualDisk", -2, disk))
    esx.call("Folder", "ha-folder-vm", "CreateVM_Task", f'<config>{spec}</config><pool type="ResourcePool">ha-root-pool</pool>')
    p.until("VM angelegt", lambda: NAME in esx.vms(), 60)


def main():
    hosts = [Esx(h, user, password) for h, _ in places]
    before = [e.vms() for e in hosts]
    assert not any(NAME in x for x in before), "Rest eines früheren Laufs"
    start_server()
    s = p.setup(p.first_password())
    ids = []
    try:
        create(hosts[0], places[0][1])
        for h, _ in places:
            r = s.call("POST", "/api/vmware", {"name": h, "host": h, "user": user, "password": password, "proxy": ""})
            job(s, "success", r["job_id"])
            seen = next(x for x in s.get("/api/identity-notices") if x["kind"] == "vmware_cert" and x["id"] == r["id"])["thumbprint"]
            job(s, "success", s.call("POST", f"/api/vmware/{r['id']}/confirm", {"thumbprint": seen})["job_id"])
            ids.append(r["id"])
        shown = lambda i: next((v for v in s.get(f"/api/agents/{ids[i]}").get("vms") or [] if v["name"] == NAME), None)
        vm = p.until("VM gemeldet", lambda: shown(0), 60)["id"]
        store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
        plan = s.call("POST", "/api/plans", {"name": "Umzug", "kind": "image", "schedule": "", "keep_last": 3, "enabled": True, "storage_id": store,
                                             "targets": [f"vm:{ids[0]}:{vm}"]})["id"]

        def backup():
            assert s.call("POST", f"/api/plans/{plan}/run")["queued"] == 1
            return job(s, "success", max(j["id"] for j in s.get("/api/jobs?limit=5") if j["type"] == "backup"), 300)

        backup()
        p.step("Beide Hosts eingebunden, VM auf dem ersten gesichert")
        create(hosts[1], places[1][1])
        hosts[0].destroy(NAME)
        p.until("Umzug erkannt", lambda: not shown(0) and (shown(1) or {}).get("backups") == 1, 400)
        targets = next(x["plan"]["targets"] for x in s.get("/api/plans") if x["plan"]["id"] == plan)
        assert targets == [f"vm:{ids[1]}:{vm}"], targets
        p.step("Umzug erkannt: Auftrag und Backup stehen beim zweiten Host")
        assert backup()["agent_id"] == ids[1]
        assert shown(1)["backups"] == 2, shown(1)
        p.step("Derselbe Auftrag sichert die VM am neuen Host")
    finally:
        for e in hosts:
            if NAME in e.vms():
                e.destroy(NAME)
    assert [e.vms() for e in hosts] == before, "auf einem Host ist etwas zurückgeblieben"
    p.step("Fertig, alles bestanden")


run(main)
