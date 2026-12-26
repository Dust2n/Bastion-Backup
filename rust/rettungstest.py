#!/usr/bin/env python3
"""Prüft das Rettungssystem mit echten Starts auf einem Proxmox-Host.

  rust/rettungstest.py ORDNER SERVER AGENT QUELLE VM MEDIUM SPEICHER NETZ ADRESSE

QUELLE ist die Nummer einer laufenden Linux-VM mit UEFI, QEMU-Gastagent und
curl, ohne Bastion-Agent, aber mit Daten unter /srv und /daten2. VM ist eine
ausgeschaltete VM mit einer Raw-Platte. In MEDIUM liegen die Dateien von rescue/linux/build.sh, der
Test legt den AGENT selbst hinein. NETZ ist eine Bridge mit DHCP, ADRESSE die
des Hosts darin. Auf dem Host braucht es smbd, sein Port 445 muss frei sein. Mit
nfs-kernel-server prüft er auch eine NFS-Freigabe. Alles, was der Test anlegt, entfernt er wieder.
"""
import base64, glob, json, re, shutil, socket, threading, time, traceback

from hilfen import *

port(18473)
source, plain, medium, storage, bridge, address = sys.argv[4:10]
p.BASE = p.BASE.replace("127.0.0.1", address)
PASS, GIB = "bastion-export", 1 << 30
copies = []


def qm(*a):
    return p.sh("qm", *a)


def conf(id):
    return dict(l.split(": ", 1) for l in qm("config", str(id)).splitlines() if ": " in l)


def ids():
    return {l.split()[0] for l in qm("list").splitlines()[1:]}


def guest(id, cmd, seconds=60):
    r = json.loads(qm("guest", "exec", str(id), "--timeout", str(seconds), "--", "bash", "-c", cmd))
    assert r.get("exitcode") == 0, r
    return r.get("out-data", "").strip()


def answers(id):
    return subprocess.run(["qm", "guest", "cmd", str(id), "ping"], capture_output=True).returncode == 0


def content(*dirs):
    """Befehl für eine Prüfsumme über Namen, Rechte, Zeiten und Inhalt."""
    find = f"find {' '.join(dirs)} -xdev"
    return (f"({find} -not -type d -printf '%p %y %m %U %G %n %s %T@ %l\\n'; {find} -type d -printf '%p %m %U %G\\n';"
            f" {find} -type f -print0 | xargs -0 sha256sum) | LC_ALL=C sort | sha256sum")


# Agent mit einer anderen Version, optional. Den Klon aktualisiert der Server
# dann von sich aus, deshalb zählt /opt nicht mit.
NEWER = os.environ.get("BASTION_NEWER")
SYSTEM = content("/usr", "/home", "/var/lib/dpkg", *([] if NEWER else ["/opt"]))
DATA = content("/srv", "/daten2")


# ---------- Medium ----------

def build_medium():
    """Tauscht den Agent im fertigen Medium aus."""
    out, extra = p.DATA + "/rescue", root + "/extra"
    os.makedirs(out)
    os.makedirs(extra + "/opt/bastion")
    shutil.copy(go_agent, extra + "/opt/bastion/bastion-agent")
    pack = "find . | cpio -o -H newc --quiet"
    more = subprocess.run(pack, shell=True, cwd=extra, stdout=subprocess.PIPE, check=True).stdout
    shutil.copy(medium + "/linux-vmlinuz", out)
    old = open(medium + "/linux-initrd.img", "rb").read()
    old += bytes(-len(old) % 512)
    with open(out + "/linux-initrd.img", "wb") as f:
        f.write(old + more)
    iso = root + "/iso/boot"
    os.makedirs(iso + "/grub")
    shutil.copy(out + "/linux-vmlinuz", iso + "/vmlinuz")
    os.link(out + "/linux-initrd.img", iso + "/initrd.img")
    with open(iso + "/grub/grub.cfg", "w") as f:
        f.write("linux /boot/vmlinuz quiet\ninitrd /boot/initrd.img\nboot\n")
    p.sh("grub-mkrescue", "-o", out + "/bastion-rescue-linux.iso", root + "/iso")
    shutil.rmtree(root + "/iso")
    # Für die Versuche hier läuft die Oberfläche auf der seriellen Konsole
    init = subprocess.run(f"zstd -dcq {medium}/linux-initrd.img | cpio -i --quiet --to-stdout init", shell=True, stdout=subprocess.PIPE, check=True)
    with open(extra + "/init", "wb") as f:
        f.write(init.stdout.replace(b"tty1", b"ttyS0"))
    os.chmod(extra + "/init", 0o755)
    more = subprocess.run(pack, shell=True, cwd=extra, stdout=subprocess.PIPE, check=True).stdout
    with open(root + "/seriell.img", "wb") as f:
        f.write(old + more)


class Machine:
    """Rechner in QEMU, der über das Rettungssystem wiederhergestellt wird."""

    def __init__(self, name, *disks, net=True, uefi=True):
        self.dir = f"{root}/{name}"
        self.name = name
        os.makedirs(self.dir)
        shutil.copy("/usr/share/pve-edk2-firmware/OVMF_VARS_4M.fd", self.dir + "/vars.fd")
        self.args = ["kvm", "-machine", "q35", "-cpu", "host", "-smp", "2", "-m", "2048", "-display", "none", "-no-reboot",
                     "-device", "virtio-scsi-pci,id=s", "-nic", "user,model=virtio-net-pci" if net else "none"]
        if uefi:
            self.args += ["-drive", "if=pflash,format=raw,readonly=on,file=/usr/share/pve-edk2-firmware/OVMF_CODE_4M.fd",
                          "-drive", f"if=pflash,format=raw,file={self.dir}/vars.fd"]
        for i, (path, serial) in enumerate(disks):
            self.args += ["-drive", f"if=none,id=d{i},file={path},format=raw,discard=unmap", "-device", f"scsi-hd,bus=s.0,drive=d{i},serial={serial}"]
        self.raw, self.x, self.outdated = b"", None, False

    def boot(self, *more):
        """Startet mit einer seriellen Konsole."""
        s = f"{self.dir}/konsole"
        if os.path.exists(s):
            os.remove(s)
        self.raw = b""
        self.x = start(self.name, *self.args, "-serial", f"unix:{s},server=on,wait=off", *more)
        self.con = socket.socket(socket.AF_UNIX)
        p.until("Konsole", lambda: self.con.connect_ex(s) == 0, 20)
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        try:
            while b := self.con.recv(65536):
                self.raw += b
        except OSError:
            pass

    def screen(self):
        """Text des letzten Bildes."""
        t = self.raw.rsplit(b"\x1b[2J", 1)[-1].decode(errors="replace")
        return re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", re.sub(r"\x1b\[\d+;\d+H", "\n", t))

    def see(self, text, seconds=60):
        def there():
            assert self.x.poll() is None, f"{self.name}: Rechner aus\n{self.screen()}"
            if "nicht aktuell" in self.screen() and not self.outdated:
                self.outdated = True
                self.keys("\r")
            return text in self.screen()
        try:
            p.until(text, there, seconds)
        except SystemExit:
            raise SystemExit(f"FEHLER: {self.name}: {text!r} erscheint nicht:\n{self.screen()}") from None
        # Der Rest des Bildes kann noch unterwegs sein
        n = -1
        while n != len(self.raw):
            n = len(self.raw)
            time.sleep(0.2)

    def keys(self, text):
        self.con.sendall(text.encode())

    def rescue(self):
        s = p.BASE
        self.boot("-kernel", medium + "/linux-vmlinuz", "-initrd", root + "/seriell.img",
                  "-append", f"console=ttyS0 quiet bastion.server={s} bastion.fp={finger}")

    def done(self, seconds=240):
        """Wartet auf das Ende und lässt den Rechner neu starten, hier geht er aus."""
        self.see("ist wiederhergestellt", seconds)
        self.keys("\r")
        self.x.wait(60)
        running.remove(self.x)

    def system(self):
        """Startet das wiederhergestellte System und spricht mit seinem Gastagenten."""
        q = f"{self.dir}/gast"
        self.boot("-device", "virtio-serial", "-chardev", f"socket,path={q},server=on,wait=off,id=q",
                  "-device", "virtserialport,chardev=q,name=org.qemu.guest_agent.0")
        c = socket.socket(socket.AF_UNIX)
        c.connect(q)
        c.settimeout(5)
        f = c.makefile("rb")

        def ask(what, **args):
            c.sendall(json.dumps({"execute": what, "arguments": args}).encode() + b"\n")
            return json.loads(f.readline())["return"]

        def alive():
            nonlocal f
            n = time.time_ns() // 1000
            try:
                got = ask("guest-sync", id=n)
                while got != n:  # Antworten auf frühere Versuche
                    got = json.loads(f.readline())["return"]
                return True
            except (OSError, ValueError, KeyError):
                f = c.makefile("rb")
                return False
        try:
            p.until(f"{self.name}: System startet", alive, 120)
        except SystemExit:
            raise SystemExit(f"FEHLER: {self.name}: Das System startet nicht:\n{self.screen()[-3000:]}") from None

        def run(cmd):
            id = ask("guest-exec", path="/bin/bash", arg=["-c", cmd], **{"capture-output": True})["pid"]
            r = p.until(cmd, lambda: (r := ask("guest-exec-status", pid=id))["exited"] and r, 90)
            out = base64.b64decode(r.get("out-data", "")).decode().strip()
            assert r["exitcode"] == 0, (out, base64.b64decode(r.get("err-data", "")).decode())
            return out
        return run

    def off(self):
        stop(self.x, signal.SIGKILL)


def disk(name, size):
    path = f"{root}/{name}.raw"
    with open(path, "wb") as f:
        f.truncate(size)
    return path


def at_once(*parts):
    """Führt Prüfungen gleichzeitig aus."""
    bad = []

    def one(f):
        try:
            f()
        except BaseException as e:
            bad.append(e)
    all = [threading.Thread(target=one, args=(f,)) for f in parts]
    [t.start() for t in all]
    [t.join() for t in all]
    for e in bad:
        print("".join(traceback.format_exception(e)), flush=True)
    if bad:
        raise SystemExit(f"{len(bad)} von {len(parts)} Teilen gescheitert")




def main():
    global finger, installed
    p.until("Gastagent", lambda: answers(source), 60)
    before = ids()
    build_medium()
    if NEWER:
        # Neuere Fassung auf dem Server: Das Rettungssystem holt sie sich beim Start
        os.makedirs(p.DATA + "/agents/linux-amd64")
        shutil.copy(NEWER, p.DATA + "/agents/linux-amd64/bastion-agent")
        with open(p.DATA + "/agents/linux-amd64/VERSION", "w") as f:
            f.write(p.sh(NEWER, "version").split()[-1])
    start_server()
    password = p.first_password()
    s = p.setup(password)
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == p.STORE)
    s.call("PUT", f"/api/storages/{store}", {"is_default": True})  # auch für die Sicherung aus dem Rettungssystem
    cmd = enroll(s)
    finger = cmd[cmd.index("--fingerprint") + 1]
    start_agent()
    host = s.agent()
    p.until("VMs gemeldet", lambda: s.get(f"/api/agents/{host['id']}").get("vms"))
    p.step("Medium mit diesem Agent gebaut, Server und Host-Agent laufen")

    # Agent in der Quelle einrichten
    t = s.call("POST", "/api/tokens", {"label": "Quelle", "days": 1, "uses": 1})["token"]
    web = start("web", "python3", "-m", "http.server", "18474", "--bind", address, "--directory", os.path.dirname(go_agent))
    guest(source, f"curl -sSfo /root/ba http://{address}:18474/{os.path.basename(go_agent)} && chmod 755 /root/ba && "
          f"/root/ba install --server {p.BASE} --token {t} --fingerprint {finger} && rm /root/ba")
    stop(web)
    src = p.until("Agent der Quelle", lambda: next((a for a in s.get("/api/agents") if a["id"] != host["id"] and a.get("online")), None), 60)
    installed = True
    mark = f"bastion-{time.time_ns()}"
    guest(source, f"echo {mark} > /home/probe.txt; sync")
    want_system, want_data, want_srv = guest(source, SYSTEM), guest(source, DATA), guest(source, content("/srv"))

    def plan(kind, agent, paths):
        body = {"name": kind, "kind": kind, "paths": paths, "schedule": "0 3 * * *", "keep_last": 9, "enabled": True, "use_snapshot": True,
                "storage_id": store, "targets": ["agent:" + agent]}
        s.call("POST", f"/api/plans/{s.call('POST', '/api/plans', body)['id']}/run")
        n = p.until("Auftrag", lambda: max((j["id"] for j in s.get("/api/jobs?limit=5") if j["status"] in ("queued", "running")), default=None), 15)
        return job(s, "success", n, 300)["message"]

    a = plan("image", src["id"], [])
    b = plan("vm", host["id"], [conf(plain)["name"]])
    image, vm = (next(x["id"] for x in s.get("/api/snapshots") if x["kind"] == k) for k in ("image", "vm"))
    p.step(f"Gesichert: ganzes System ({a}), ausgeschaltete VM ({b})")

    clone = {}

    def as_vm():
        o = {"agent_id": host["id"], "volume": "", "name": "bprobe-image", "storage": storage, "cpus": 2, "memory_mib": 2048, "recovery_switch": bridge,
             "network": bridge, "start": True, "restore_mode": "new"}
        j = job(s, "success", s.call("POST", f"/api/snapshots/{image}/restore-vm", o)["job_id"], 300)
        id = next(i for i in ids() - before if conf(i)["name"] == "bprobe-image")
        copies.append(id)
        # Ein Systemabbild kennt die Einstellungen der VM nicht, auch nicht den Gastagenten
        new = p.until("eigene Identität", lambda: next((a for a in s.get("/api/agents") if a["id"] not in (src["id"], host["id"]) and a.get("online")), None), 120)
        qm("shutdown", id, "--timeout", "60")
        qm("set", id, "--agent", "1")
        qm("start", id)
        p.until("Gastagent der neuen VM", lambda: answers(id), 120)
        assert guest(id, SYSTEM) == want_system and guest(id, DATA) == want_data, "Inhalt anders"
        assert "vgdaten-swap" in guest(id, "readlink -f /dev/vgdaten/swap; ls /dev/mapper; swapon --show; systemctl --failed --no-legend")
        assert not guest(id, "systemctl --failed --no-legend")
        assert int(guest(id, "stat -c %b /srv/loch")) < 4096, "Lücken der Datei sind ausgeschrieben"
        clone.update(id=id, agent=new["id"])
        p.step(f"Ganzes System als neue VM: alle Platten gleich, eigener Agent, keine Fehler im Gast ({j['message']})")

    def by_code():
        r = s.call("POST", f"/api/snapshots/{image}/restore-image", {"mode": "media"})
        small, target = disk("klein", GIB), disk("ziel", 4 * GIB)
        m = Machine("code", (small, "KLEIN"), (target, "ZIEL"))
        m.rescue()
        m.see("Bastion Rettungssystem", 200)
        m.see("erreichbar")
        m.keys("3")
        m.see("8-stelligen")
        m.keys(r["code"].lower() + "\r")
        m.see("Zieldatenträger wählen")
        # In welcher Reihenfolge Linux die Platten findet, ist Zufall
        def both():
            found = [l for l in m.screen().splitlines() if "QEMU HARDDISK" in l]
            return len(found) == 2 and found
        rows = p.until("beide Platten in der Liste", both, 20)
        down = {size: "\x1b[B" * next(i for i, l in enumerate(rows) if size in l) + "\r" for size in ("1 GiB", "4 GiB")}
        m.keys(down["1 GiB"])
        m.see("Zu klein")
        m.keys("\r")
        m.see("Zieldatenträger wählen")
        m.keys(down["4 GiB"])
        m.see("ALLE DATEN")
        assert os.stat(target).st_blocks == 0, "vor der Bestätigung geschrieben"
        # Zum Prüfen dieses Hinweises Server und Agent verschieden benennen (BASTION_VERSION)
        versions = [p.sh(x, "version").split()[-1] for x in (server, NEWER or go_agent)]
        assert versions[1] in m.screen(), (versions, m.screen())
        assert m.outdated == (versions[0] != versions[1]), versions
        m.keys("JA\r")
        m.done()
        j = job(s, "success", r["job_id"], 10)
        assert os.stat(small).st_blocks == 0, "falsche Platte beschrieben"
        run = m.system()
        assert run(SYSTEM) == want_system and run("cat /home/probe.txt") == mark, "Inhalt anders"
        size = int(run("lsblk -bdno SIZE $(findmnt -no SOURCE /)"))
        assert 3 * GIB < size < 4 * GIB, size
        m.off()
        os.remove(target)
        p.step(f"Mit Code vom Rettungsmedium auf kleinere Platte, startet, Inhalt gleich ({j['message']})")

    def raw_vm():
        original = p.sh("pvesm", "path", next(v for k, v in conf(plain).items() if re.fullmatch(r"(scsi|virtio|sata)0", k)).split(",")[0]).strip()
        with open(original, "rb") as f:
            n = f.seek(0, 2)
        target = disk("vm-ziel", n + GIB)
        with open(target, "r+b") as f:  # Reste einer früheren Nutzung
            for at in (5 << 20, n - (5 << 20), n + 1000, n + GIB - 4096):
                f.seek(at)
                f.write(b"alt" * 1000)
        m = Machine("roh", (target, "ZIEL"), uefi=conf(plain).get("bios") == "ovmf")
        m.rescue()
        m.see("Bastion Rettungssystem", 200)
        m.see("erreichbar")
        m.keys("2")
        m.see("Benutzer:")
        m.keys("\r")
        m.see("Passwort:")
        m.keys(password + "\r")
        m.see("Rechner wählen")
        rows = [l for l in m.screen().splitlines() if re.search(r"\d\d\.\d\d\.\d{4}", l)]
        assert len(rows) == 2, m.screen()
        m.keys("\x1b[B" * next(i for i, l in enumerate(rows) if host["hostname"] in l) + "\r")
        m.see("Backup von")
        m.keys("\r")
        m.see("Zieldatenträger wählen")
        m.keys("\r")
        m.see("ALLE DATEN")
        m.keys("JA\r")
        m.done()
        with open(original, "rb") as a, open(target, "rb") as b:
            for at in range(0, n - (1 << 20), 1 << 20):
                x, y = a.read(1 << 20), b.read(1 << 20)
                assert x == y or at == 0 and x[4096 * 5:] == y[4096 * 5:], f"anders bei {at}"
            b.seek(n + 1000)
            assert not any(b.read(3000)), "alte Daten hinter der Kopie"
        parts = p.sh("sgdisk", "-v", target)
        assert "No problems found" in parts, parts
        run = m.system()
        assert run("cat /etc/hostname")
        m.off()
        os.remove(target)
        p.step("Platte einer VM nach Anmeldung auf einen Rechner geschrieben: Byte für Byte gleich, startet")

    def from_file():
        url = s.call("POST", f"/api/snapshots/{image}/export", {"passphrase": PASS})["url"]
        usb, target = disk("usb", 2 * GIB), disk("datei-ziel", 8 * GIB)
        p.sh("mkfs.ext4", "-qF", usb)
        dir = root + "/usb"
        os.makedirs(dir)
        p.sh("mount", usb, dir)
        try:
            with s.web.open(p.BASE + url, timeout=60) as r, open(dir + "/sicherung.bastion", "wb") as f:
                shutil.copyfileobj(r, f, 1 << 20)
        finally:
            p.sh("umount", dir)
        old = p.sh("sha256sum", usb)
        m = Machine("datei", (usb, "USB"), (target, "ZIEL"), net=False)
        m.rescue()
        m.see("1 Exportdatei(en) gefunden", 200)
        m.keys("1")
        m.see("sicherung.bastion")
        m.keys("\r")
        m.see("Passwort der Datei")
        m.keys("falsch\r")
        m.see("Passwort falsch")
        m.keys("\r")
        m.see("Bastion Rettungssystem")
        m.keys("1")
        m.see("sicherung.bastion")
        m.keys("\r")
        m.see("Passwort der Datei")
        m.keys(PASS + "\r")
        m.see("Zieldatenträger wählen")
        assert "USB" not in m.screen(), "Platte mit der Exportdatei angeboten"
        m.keys("\r")
        m.see("ALLE DATEN")
        m.keys("JA\r")
        m.done()
        assert p.sh("sha256sum", usb) == old, "Platte mit der Exportdatei verändert"
        run = m.system()
        assert run(SYSTEM) == want_system and run("cat /home/probe.txt") == mark, "Inhalt anders"
        m.off()
        os.remove(target)
        os.remove(usb)
        p.step("Ohne Netz aus einer Exportdatei: falsches Passwort abgelehnt, startet, Inhalt gleich")

    def save():
        """Ein Rechner mit Kopien der beiden Platten der Quelle sichert sich selbst."""
        qm("shutdown", source, "--timeout", "90")
        own = []
        for n in ("scsi0", "scsi1"):
            own.append(f"{root}/eigen-{n}.raw")
            volume = conf(source)[n].split(",")[0]
            p.sh("lvchange", "-ay", "-K", dev := p.sh("pvesm", "path", volume).strip())
            p.sh("dd", f"if={dev}", f"of={own[-1]}", "bs=4M", "conv=sparse", "status=none")
        qm("start", source)
        share = root + "/freigabe"
        os.makedirs(share + "/pc")
        smb = f"{root}/smb.conf"
        with open(smb, "w") as f:
            f.write("[global]\nserver role = standalone server\nmap to guest = never\nload printers = no\ndisable spoolss = yes\nbind interfaces only = yes\n"
                    f"interfaces = {address}\nsmb ports = 445\nprivate dir = {root}/smb\nstate directory = {root}/smb\ncache directory = {root}/smb\n"
                    f"lock directory = {root}/smb\npid directory = {root}/smb\nncalrpc dir = {root}/smb/rpc\n[daten]\npath = {share}\nread only = no\n")
        os.makedirs(root + "/smb")
        p.sh("smbpasswd", "-c", smb, "-a", "-s", "root", input=f"{PASS}\n{PASS}\n")
        smbd = start("smbd", "smbd", "-F", "-s", smb)
        usb = disk("sicher-usb", 3 * GIB)
        m = Machine("sichern", (own[0], "SYSTEM"), (own[1], "DATEN"), (usb, "USB"))
        old = p.sh("sha256sum", *own)
        m.rescue()
        m.see("Bastion Rettungssystem", 200)
        m.see("erreichbar")

        def begin(target, without=None):
            m.keys("5")
            m.see("Was soll gesichert werden", 60)
            rows = [l.split()[0:3] for l in m.screen().splitlines() if "[x]" in l or " immer " in l]
            assert ["immer", "/"] in [r[:2] for r in rows] and ["[x]", "/srv"] in [r[:2] for r in rows], m.screen()
            m.keys(" ")  # Fest, ändert nichts
            if without:
                m.keys("\x1b[B" * next(i for i, r in enumerate(rows) if r[1] == without) + " ")
                m.see("[ ]")
            m.keys("\r")
            m.see("Wohin soll das Backup", 60)
            assert src["hostname"] in m.screen(), m.screen()
            m.keys(target)

        def new_file(without=None, secret=True):
            m.see("Zusammenfassung")
            assert "Hinweis" not in m.screen() and "/srv" in m.screen() and "/daten2" in m.screen(), m.screen()
            assert ("/daten2 (abgewählt)" in m.screen()) == bool(without), m.screen()
            m.keys("1")
            m.see("Neues Passwort")
            m.keys("kurz\r")
            m.see("braucht mindestens")
            m.keys("\r")
            m.see("Neues Passwort")
            m.keys("\r")
            m.see("Zum Fortfahren JA")
            m.keys("\x1b" if secret else "JA\r")
            for text in ("Neues Passwort", "wiederholen") if secret else ():
                m.see(text)
                m.keys(PASS + "\r")
            m.see("Backup fertig", 240)
            m.keys("1")
            m.see("Geprüft: Die Datei ist vollständig", 120)
            m.keys("2")
            m.see("Bastion Rettungssystem")

        begin("1")
        m.see("Ziel wählen")
        m.see("Neu formatieren  ")
        rows = m.screen().splitlines()
        offered = sum("Neu formatieren  " in l for l in rows)
        m.keys("\x1b[B" * sum("/dev/" in l for l in rows) + "\r")
        m.see("ALLE DATEN")
        # Zum Formatieren steht nur die leere Platte da, nicht das System
        assert offered == 1 and re.search(r"Serie: +USB\b", m.screen()), m.screen()
        m.keys("JA\r")
        new_file()

        def sign_in(password):
            m.see("Freigabe: ")
            m.keys(f"\\\\{address}\\daten\\pc\r")
            m.see("Benutzer:")
            m.keys("root\r")
            m.see("Passwort:")
            m.keys(password + "\r")

        begin("2", "/daten2")
        sign_in("falsches Passwort")
        m.see("error(13)")  # keine Berechtigung
        m.keys("\r")
        m.see("Wohin soll das Backup")
        m.keys("2")
        sign_in(PASS)
        new_file("/daten2", secret=False)
        # Ohne Passwort gesichert: Auch der Server nimmt die Datei an
        public = glob.glob(f"{share}/pc/*.bastion")[0]
        assert s.call("POST", f"/api/import-file?check&path={public}", None, {"X-Bastion-Passphrase": ""})["hostname"] == src["hostname"]

        nfs = f"{root}/nfs" if shutil.which("exportfs") else None
        if nfs:
            os.makedirs(nfs)
            p.sh("exportfs", "-o", "rw,no_root_squash,insecure,no_subtree_check,fsid=77", f"*:{nfs}")
            begin("2")
            m.see("Freigabe: ")
            m.keys(f"{address}:{nfs}/gibt-es-nicht\r")
            m.see("nicht erreichbar", 90)
            m.keys("\r")
            m.see("Wohin soll das Backup")
            m.keys("2")
            m.see("Freigabe: ")
            m.keys(f"{address}:{nfs}\r")
            new_file()
            assert len(glob.glob(nfs + "/*.bastion")) == 1 and not glob.glob(nfs + "/*.teil"), os.listdir(nfs)

        # Eine abgebrochene Wiederherstellung bleibt offen und darf nicht stören
        r = s.call("POST", f"/api/snapshots/{image}/restore-image", {"mode": "media"})
        t = s.call("POST", "/api/rescue/code", {"code": r["code"]})["token"]
        s.call("GET", "/api/rescue/info", None, {"Authorization": "Bearer restore:" + t})
        assert s.get(f"/api/jobs/{r['job_id']}")["status"] == "running"
        known = {x["id"] for x in s.get("/api/snapshots")}
        begin("3")
        m.see("Benutzer:")
        m.keys("\r")
        m.see("Passwort:")
        m.keys(password + "\r")
        m.see("System wählen")
        m.keys("\r")
        m.see("Zusammenfassung")
        m.keys("1")
        m.see("Backup fertig", 240)
        m.keys("\r")
        m.see("Bastion Rettungssystem")
        m.off()
        assert p.sh("sha256sum", *own) == old, "Die gesicherten Platten haben sich verändert"
        offline = next(x for x in s.get("/api/snapshots") if x["id"] not in known)
        keys = {v["key"] for v in s.get(f"/api/snapshots/{offline['id']}")["volumes"]}
        assert {"/", "/srv", "/daten2", "/boot/efi"} <= keys, keys
        assert offline["agent_id"] == src["id"] and offline["new_bytes"] < offline["bytes"] / 20, offline
        [os.remove(f) for f in own]
        p.step(f"Rechner im Rettungssystem gesichert: auf eine dabei formatierte Platte, SMB{', NFS' if nfs else ''} und Server ({offline['new_bytes'] >> 20} MiB neu), seine Platten sind unverändert")

        def restored(name, disks, choose, net=True, data=True, daten2=True):
            """`data`: auch die zweite Platte zurückspielen"""
            target, second = disk(name, 8 * GIB), disk(name + "-daten", 3 * GIB)
            with open(second, "r+b") as f:
                f.write(os.urandom(1 << 20))
            untouched = p.sh("sha256sum", second)
            m = Machine(name, *disks, (target, "ZIEL"), (second, "ZWEITE"), net=net)
            m.rescue()
            m.see("Bastion Rettungssystem", 200)
            choose(m)
            m.see("Zieldatenträger wählen")
            # Linux meldet die Platten nicht immer in derselben Reihenfolge
            rows = [l for l in m.screen().splitlines() if "QEMU HARDDISK" in l]
            m.keys("\x1b[B" * next(i for i, l in enumerate(rows) if "ZIEL" in l) + "\r")
            m.see("Weitere Platte: ")
            assert "ZWEITE" in m.screen() and "ZIEL" not in m.screen(), m.screen()
            m.keys("\r" if data else "\x1b")
            m.see("ALLE DATEN")
            assert ("Dazu:" in m.screen(), "Ohne:" in m.screen()) == (data, not data), m.screen()
            m.keys("JA\r")
            m.done()
            assert (p.sh("sha256sum", second) == untouched) != data, "zweite Platte"
            run = m.system()
            assert run(SYSTEM) == want_system and run("cat /home/probe.txt") == mark, "Inhalt anders"
            at = run("findmnt -rno TARGET").split()
            assert ("/srv" in at, "/daten2" in at) == (data, data and daten2), at
            if data and daten2:
                assert run(DATA) == want_data and "vgdaten-swap" in run("cat /proc/swaps; ls -l /dev/mapper"), "Daten anders"
            elif data:
                assert run(content("/srv")) == want_srv, "/srv anders"
            m.off()
            os.remove(target)
            os.remove(second)

        def open_file(m):
            m.see("Exportdatei wählen")
            m.keys("\r")

        def from_disk(m):
            m.keys("1")
            open_file(m)
            m.see("Passwort der Datei")
            m.keys(PASS + "\r")

        def from_share(m):
            m.keys("4")
            m.see("Freigabe: ")
            m.keys(f"//{address}/daten/pc\r")
            m.see("Benutzer:")
            m.keys("root\r")
            m.see("Passwort:")
            m.keys(PASS + "\r")
            open_file(m)  # ohne Passwort gesichert, also auch keine Frage danach

        def from_nfs(m):
            m.keys("4")
            m.see("Freigabe: ")
            m.keys(f"{address}:{nfs}\r")
            open_file(m)
            m.see("Passwort der Datei")
            m.keys(PASS + "\r")

        def from_server(m):
            m.see("erreichbar")
            code = s.call("POST", f"/api/snapshots/{offline['id']}/restore-image", {"mode": "media"})["code"]
            m.keys("3")
            m.see("8-stelligen")
            m.keys(code + "\r")

        at_once(lambda: restored("platte", [(usb, "USB")], from_disk, net=False), lambda: restored("freigabe-ziel", [], from_share, daten2=False),
                lambda: restored("server-ziel", [], from_server, data=False))
        if nfs:
            restored("nfs-ziel", [], from_nfs)
            p.sh("exportfs", "-u", f"*:{nfs}")
        stop(smbd)
        os.remove(usb)
        p.step("Alle diese Sicherungen zurückgespielt: mit zweiter Platte, ohne abgewähltes Laufwerk und nur das System")

    at_once(as_vm, by_code, raw_vm, from_file, save)

    # Die neue VM spielt sich im laufenden Betrieb selbst zurück
    id = clone["id"]
    guest(id, "echo anders > /home/probe.txt; rm /usr/bin/vi* -f; sync")
    boot = guest(id, "cat /proc/sys/kernel/random/boot_id")
    r = s.call("POST", f"/api/snapshots/{image}/restore-image", {"mode": "live", "agent_id": clone["agent"]})
    j = job(s, "success", r["job_id"], 300)
    p.until("Neustart", lambda: answers(id) and guest(id, "cat /proc/sys/kernel/random/boot_id") != boot, 180)
    assert guest(id, SYSTEM) == want_system and guest(id, "cat /home/probe.txt") == mark, "Inhalt anders"
    assert not guest(id, "ls /boot/bastion /etc/grub.d/42_bastion 2>/dev/null; true"), "Rest des Rettungssystems"
    p.step(f"Laufendes System hat sich selbst zurückgespielt und neu gestartet ({j['message']})")
    remove(id)
    assert ids() == before
    p.step("Fertig, alles bestanden")


installed = False


def remove(id):
    assert conf(id)["name"].startswith("bprobe-"), conf(id)
    subprocess.run(["qm", "stop", id], capture_output=True)
    qm("destroy", id, "--purge")
    copies.remove(id)


try:
    run(main)
finally:
    for id in copies[:]:
        remove(id)
    if installed:
        guest(source, "/opt/bastion/bastion-agent uninstall; rm -rf /etc/bastion /var/lib/bastion /opt/bastion /home/probe.txt")
