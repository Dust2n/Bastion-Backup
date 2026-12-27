"""Rechner in QEMU für die Tests des Rettungssystems, bedient über die serielle Konsole."""
import re, shutil, socket, threading, time, traceback

from hilfen import *

FIRMWARE = "/usr/share/pve-edk2-firmware/OVMF_"


def init_on_serial(medium):
    """Ergänzung zum Initramfs, mit der die Oberfläche auf der seriellen Konsole läuft."""
    extra = root + "/extra"
    os.makedirs(extra + "/opt/bastion")
    shutil.copy(go_agent, extra + "/opt/bastion/bastion-agent")
    init = subprocess.run(f"zstd -dcq {medium}/linux-initrd.img | cpio -i --quiet --to-stdout init", shell=True, stdout=subprocess.PIPE, check=True)
    with open(extra + "/init", "wb") as f:
        f.write(init.stdout.replace(b"tty1", b"ttyS0"))
    os.chmod(extra + "/init", 0o755)
    more = subprocess.run("find . | cpio -o -H newc --quiet", shell=True, cwd=extra, stdout=subprocess.PIPE, check=True).stdout
    old = open(medium + "/linux-initrd.img", "rb").read()
    return old + bytes(-len(old) % 512) + more


class Rechner:
    """Rechner in QEMU, der über das Rettungssystem wiederhergestellt wird."""

    def __init__(self, name, *disks, net=True, uefi=True, secure=False):
        self.dir = f"{root}/{name}"
        self.name = name
        os.makedirs(self.dir)
        shutil.copy(FIRMWARE + ("VARS_4M.ms.fd" if secure else "VARS_4M.fd"), self.dir + "/vars.fd")
        self.args = ["kvm", "-machine", "q35,smm=on" if secure else "q35", "-cpu", "host", "-smp", "2", "-m", "2048", "-display", "none", "-no-reboot",
                     "-device", "virtio-scsi-pci,id=s", "-nic", net if isinstance(net, str) else "user,model=virtio-net-pci" if net else "none"]
        if uefi:
            self.args += ["-drive", f"if=pflash,format=raw,readonly=on,file={FIRMWARE}CODE_4M{'.secboot' * secure}.fd",
                          "-drive", f"if=pflash,format=raw,file={self.dir}/vars.fd"]
        if secure:
            self.args += ["-global", "driver=cfi.pflash01,property=secure,value=on"]
        for i, (path, serial) in enumerate(disks):
            self.args += ["-drive", f"if=none,id=d{i},file={path},format={'qcow2' if path.endswith('.qcow2') else 'raw'},discard=unmap", "-device", f"scsi-hd,bus=s.0,drive=d{i},serial={serial}"]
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
            with open(self.dir + "/konsole.txt", "ab") as f:
                while b := self.con.recv(65536):
                    self.raw += b
                    f.write(b)
                    f.flush()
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

    def done(self, seconds=240):
        """Wartet auf das Ende und lässt den Rechner neu starten, hier geht er aus."""
        self.see("ist wiederhergestellt", seconds)
        self.keys("\r")
        self.x.wait(60)
        running.remove(self.x)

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
