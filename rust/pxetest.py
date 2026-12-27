#!/usr/bin/env python3
"""Startet Rechner über das Netz ins Rettungssystem, sichert sie und spielt sie zurück.

  sudo rust/pxetest.py ORDNER SERVER AGENT MEDIUM [LINUX WINDOWS]

In MEDIUM liegen die Dateien von rescue/linux/build.sh, gebaut mit dem AGENT.
LINUX und WINDOWS sind Platten installierter Systeme, das Linux für altes BIOS
mit Anmeldung auf der seriellen Konsole. Sie werden nur gelesen. Braucht KVM,
OVMF und dnsmasq. Alles läuft in einem eigenen Netz ohne Verbindung nach
außen. Die Adressen vergibt dort ein DHCP-Server, der vom Netzwerkstart nichts weiß.
"""
import json, os, re, shutil, socket, subprocess, sys, time

from rechner import *

PORT = 8443
port(PORT)
medium, sources = os.path.abspath(sys.argv[4]), sys.argv[5:7]
SERVER = "10.9.0.2"
p.BASE = f"https://{SERVER}:{PORT}"
CARDS = 7


def network():
    """Eigenes Netz für diesen Test. Es verschwindet mit ihm."""
    os.unshare(os.CLONE_NEWNET)
    ip = lambda *a: p.sh("ip", *a)
    ip("link", "set", "lo", "up")
    ip("link", "add", "br0", "type", "bridge")
    ip("addr", "add", SERVER + "/24", "dev", "br0")
    ip("link", "set", "br0", "up")
    for i in range(CARDS):
        ip("tuntap", "add", f"tap{i}", "mode", "tap")
        ip("link", "set", f"tap{i}", "master", "br0", "up")
    router = start("dhcp", "unshare", "-n", "sh", "-c", "until ip link set eth9 up 2>/dev/null; do sleep 0.1; done; ip addr add 10.9.0.1/24 dev eth9;"
                   f" exec dnsmasq --no-daemon --port=0 --conf-file=/dev/null --user=root --dhcp-range=10.9.0.50,10.9.0.90,1h --dhcp-leasefile={root}/leases")
    time.sleep(0.5)
    ip("link", "add", "vdhcp", "type", "veth", "peer", "name", "eth9")
    ip("link", "set", "vdhcp", "master", "br0", "up")
    ip("link", "set", "eth9", "netns", str(router.pid))


def supply():
    """Das Medium neben dem Server, mit der Oberfläche auf der seriellen Konsole."""
    os.makedirs(root + "/programm/rescue/linux")
    program = shutil.copy(server, root + "/programm/server")
    folder = root + "/programm/rescue/linux"
    shutil.copytree(medium + "/pxe", folder + "/pxe")
    with open(medium + "/medium.json") as f:
        about = json.load(f)
    with open(folder + "/bastion-rescue-linux.iso", "wb") as f:
        for name, b in (("config", b"@BASTION@".ljust(400)), ("kernel", open(medium + "/linux-vmlinuz", "rb").read()), ("initrd", init_on_serial(medium))):
            about[name] = [f.tell(), len(b)]
            f.write(b)
    with open(folder + "/medium.json", "w") as f:
        json.dump(about, f)
    return program


def from_net(name, card, *disks, **kind):
    m = Rechner(name, *disks, net=False, **kind)
    begin = time.time()
    m.boot("-netdev", f"tap,id=n,ifname=tap{card},script=no,downscript=no",
           "-device", f"virtio-net-pci,netdev=n,mac=52:54:00:09:00:{card:02x},bootindex=1", "-monitor", f"unix:{m.dir}/monitor,server=on,wait=off")
    m.see("Bastion Rettungssystem", 200)
    m.see("erreichbar")
    p.step(f"{name}: nach {time.time() - begin:.0f} Sekunden im Rettungssystem, Server erreichbar")
    return m


def picture(m):
    """Bild der Konsole, für das Auge."""
    c = socket.socket(socket.AF_UNIX)
    c.connect(m.dir + "/monitor")
    c.sendall(f"screendump {root}/{m.name}.ppm\n".encode())
    time.sleep(2)
    c.close()


def there_and_back(s, password, name, card, source, check, **kind):
    copy, target = f"{root}/{name}-quelle.qcow2", f"{root}/{name}-ziel.qcow2"
    p.sh("qemu-img", "create", "-q", "-f", "qcow2", "-b", os.path.realpath(source), "-F", "raw", copy)
    size = json.loads(p.sh("qemu-img", "info", "--output=json", copy))["virtual-size"]
    p.sh("qemu-img", "create", "-q", "-f", "qcow2", target, str(size))

    def login(m):
        m.see("Benutzer:")
        m.keys("\r")
        m.see("Passwort:")
        m.keys(password + "\r")

    m = from_net(name + "-sichern", card, (copy, "QUELLE"), **kind)
    m.keys("5")
    m.see("Wohin soll das Backup", 60)
    m.keys("3")
    login(m)
    m.see("Zusammenfassung")
    m.keys("1")
    m.see("Backup fertig", 900)
    m.off()
    p.step(f"{name}: gesichert")

    m = from_net(name + "-zurueck", card + 1, (target, "ZIEL"), **kind)
    m.keys("2")
    login(m)
    m.see("Rechner und VMs")
    m.keys(name + "\r")  # steht im Namen des Betriebssystems
    m.see("Größe")
    m.keys("\r")
    m.see("Zieldatenträger wählen")
    m.keys("\r")
    m.see("ALLE DATEN")
    m.keys("JA\r")
    m.done(900)
    # Ohne Netz, damit sicher die Platte startet
    m = Rechner(name + "-start", (target, "ZIEL"), net=False, **kind)
    m.boot("-m", "4096", "-monitor", f"unix:{m.dir}/monitor,server=on,wait=off")
    check(m)
    picture(m)
    m.off()
    p.step(f"{name}: zurückgespielt und gestartet")


def main():
    network()
    program = supply()
    p.make_data()
    srv = start_server(program)
    password = p.first_password()
    s = p.setup(password)
    assert not s.get("/api/rescue-status")["pxe"]["on"]
    s.call("PUT", "/api/settings", {"pxe_enabled": "1"})
    s.call("PUT", "/api/settings", {"pxe_ip": SERVER})
    status = s.get("/api/rescue-status")["pxe"]
    assert status == {"on": True, "ip": SERVER, "errors": []}, status
    p.step("Netzwerkstart eingeschaltet, ohne Neustart")
    parts = [lambda: from_net("uefi", 0).off(), lambda: from_net("secureboot", 1, secure=True).off(), lambda: from_net("bios", 2, uefi=False).off()]
    if sources:
        parts += [lambda: there_and_back(s, password, "linux", 3, sources[0], lambda m: m.see("login:", 180), uefi=False),
                  lambda: there_and_back(s, password, "windows", 5, sources[1], lambda m: time.sleep(90), secure=True)]
    at_once(*parts)
    s.call("PUT", "/api/settings", {"pxe_enabled": "0"})
    try:
        socket.create_connection((SERVER, 8080), 3).close()
        raise SystemExit("FEHLER: PXE läuft nach dem Ausschalten weiter")
    except ConnectionRefusedError:
        pass
    assert stop(srv) == 0
    p.step("Fertig, alles bestanden")


run(main)
