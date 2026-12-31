#!/usr/bin/env python3
"""Praxistest mit den echten Paketen, wie auf einem Kundenserver.

  sudo tools/praxistest.py NEU.deb [ALT.deb]

Mit ALT.deb beginnt der Test in der alten Version und aktualisiert dann.
Er installiert und LÖSCHT Bastion auf diesem Rechner. Deshalb läuft er nur
auf einem System ohne Bastion, zum Beispiel in der CI oder einer Wegwerf-VM.
"""
import base64, hashlib, http.cookiejar, json, os, shutil, ssl, stat, subprocess, sys, time
import urllib.error, urllib.request

BASE = "https://127.0.0.1:8443"
DATA = "/var/lib/bastion-server"
WORK = "/srv/bastion-praxistest"
SRC, STORE = WORK + "/daten", WORK + "/speicher"
PASS = "nur-fuer-den-test-1"
start = time.time()


def step(text):
    print(f"[{time.time() - start:5.1f} s] {text}", flush=True)


def sh(*cmd, **kw):
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **kw)
    if r.returncode:
        raise SystemExit(f"FEHLER: {' '.join(cmd)}\n{r.stdout}")
    return r.stdout


def until(what, check, seconds=90):
    end = time.time() + seconds
    while time.time() < end:
        try:
            v = check()
        except OSError:  # Dienst startet gerade neu
            v = None
        if v:
            return v
        time.sleep(0.5)
    raise SystemExit(f"FEHLER: Zeit abgelaufen: {what}")


class Server:
    def __init__(self):
        ctx = ssl.create_default_context()
        ctx.check_hostname, ctx.verify_mode = False, ssl.CERT_NONE  # selbst signiert
        self.web = urllib.request.build_opener(
            urllib.request.HTTPSHandler(context=ctx),
            urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))

    def call(self, method, path, body=None, head=None, raw=False):
        req = urllib.request.Request(
            BASE + path, method=method, headers={"X-Bastion": "1", "Content-Type": "application/json", **(head or {})},
            data=None if method == "GET" else json.dumps(body or {}).encode())
        try:
            with self.web.open(req, timeout=120) as r:
                return r.read() if raw else json.load(r)
        except urllib.error.HTTPError as e:
            raise SystemExit(f"FEHLER: {method} {path}: {e.code} {e.read().decode(errors='replace')}")

    def get(self, path):
        return self.call("GET", path)

    def login(self, password):
        until("Server antwortet", lambda: self.web.open(BASE + "/", timeout=5).status == 200)
        self.call("POST", "/api/login", {"name": "admin", "password": password})

    def wait_job(self, job):
        def done():
            j = self.get(f"/api/jobs/{job}")
            if j["status"] in ("failed", "canceled"):
                raise SystemExit(f"FEHLER: Vorgang {j['type']}: {j.get('message')}\n{j.get('log')}")
            return j if j["status"] == "success" else None
        return until(f"Vorgang {job}", done, 180)

    def agent(self, version=None):
        def online():
            a = [a for a in self.get("/api/agents") if a.get("online") and not a.get("removed")]
            return a[0] if a and version in (None, a[0]["version"]) else None
        return until("Agent verbunden" + (f" mit Version {version}" if version else ""), online, 120)

    def backup(self, plan):
        before = max([j["id"] for j in self.get("/api/jobs")] or [0])
        assert self.call("POST", f"/api/plans/{plan}/run")["queued"] == 1
        job = until("Sicherung eingereiht", lambda: max(
            [j["id"] for j in self.get("/api/jobs") if j["id"] > before and j["type"] == "backup"] or [0]))
        return self.wait_job(job)["snapshot_id"]  # die Zeit allein ist in derselben Sekunde nicht eindeutig

    def restore(self, snap, want, name, **kw):
        target = f"{WORK}/{name}"
        r = self.call("POST", f"/api/snapshots/{snap}/restore",
                      {"volume": SRC, "paths": [], "target": target, "overwrite": "always", **kw})
        self.wait_job(r["job_id"])
        compare(want, tree(target))

    def enroll(self):
        cmd = self.call("POST", "/api/tokens", {"label": "Praxistest", "days": 1, "uses": 1})["commands"]["linux"]
        out = sh("bash", "-c", cmd)
        if not os.path.exists("/opt/bastion/bastion-agent"):
            raise SystemExit("FEHLER: Agent nicht installiert\n" + out)
        return self.agent()


def tree(root):
    """Alles, was nach der Wiederherstellung gleich sein muss."""
    out, inodes = {}, {}
    for d, dirs, files in os.walk(root):
        for n in dirs + files:
            p = os.path.join(d, n)
            rel, st = os.path.relpath(p, root), os.lstat(p)
            e = {"typ": stat.S_IFMT(st.st_mode), "besitzer": (st.st_uid, st.st_gid)}
            if stat.S_ISLNK(st.st_mode):
                e["ziel"] = os.readlink(p)
            else:
                e["rechte"], e["zeit"] = stat.S_IMODE(st.st_mode), int(st.st_mtime)
                e["attribute"] = {a: os.getxattr(p, a) for a in os.listxattr(p) if a.startswith("user.")}
            if stat.S_ISREG(st.st_mode):
                with open(p, "rb") as f:
                    e["inhalt"] = hashlib.file_digest(f, "sha256").hexdigest()
                if st.st_nlink > 1:
                    inodes.setdefault(st.st_ino, []).append(rel)
            out[rel] = e
    out["Hardlinks"] = sorted(sorted(v) for v in inodes.values())
    return out


def compare(want, got):
    bad = [f"  {k}: erwartet {want.get(k)}, erhalten {got.get(k)}" for k in sorted(want.keys() | got.keys()) if want.get(k) != got.get(k)]
    if bad:
        raise SystemExit("FEHLER: Wiederherstellung weicht ab\n" + "\n".join(bad[:20]))


def make_data():
    os.makedirs(SRC + "/ordner/tief")
    os.makedirs(SRC + "/leerer Ordner")
    os.makedirs(SRC + "/Umlaute äöü")
    big = os.urandom(20 << 20)
    for name, data in {"leer": b"", "klein.txt": b"hallo", "ordner/mittel.bin": big[:300 << 10],
                       "ordner/tief/gross.bin": big, "ordner/tief/kopie.bin": big,
                       "Umlaute äöü/Grüße.txt": "Grüße".encode(), "nur-root": b"geheim"}.items():
        with open(f"{SRC}/{name}", "wb") as f:
            f.write(data)
    for i in range(500):
        with open(f"{SRC}/ordner/{i:03}.txt", "w") as f:
            f.write(f"Datei {i}\n" * i)
    os.link(SRC + "/klein.txt", SRC + "/ordner/hardlink.txt")
    os.symlink("ordner/mittel.bin", SRC + "/verweis")
    os.chmod(SRC + "/nur-root", 0o600)
    os.chown(SRC + "/leer", 1234, 2345)
    os.setxattr(SRC + "/leer", "user.test", b"wert")
    os.utime(SRC + "/leer", (10**9, 10**9))


def install(deb):
    sh("apt-get", "install", "-y", "-qq", os.path.abspath(deb), env={**os.environ, "DEBIAN_FRONTEND": "noninteractive"})
    return sh("dpkg-query", "-W", "-f", "${Version}", "bastion-server")


def first_password():
    path = DATA + "/initial-admin-password.txt"
    until("Startpasswort", lambda: os.path.exists(path) and os.path.getsize(path))
    text = open(path, encoding="utf-8").read()
    return text.split()[-1]


def setup(password):
    s = Server()
    s.login(password)
    s.call("PUT", "/api/settings", {"public_url": BASE})
    s.call("POST", "/api/storages", {"name": "Praxistest", "kind": "local", "path": STORE})
    return s


def main(new, old=None):
    os.makedirs(STORE)
    make_data()
    v = install(old or new)
    step(f"Server {v} installiert")
    password = first_password()
    s = setup(password)
    store = next(x["id"] for x in s.get("/api/storages") if x["path"] == STORE)
    agent = s.enroll()
    step(f"Agent {agent['version']} angebunden")
    plan = {"name": "Praxistest", "kind": "files", "paths": [SRC], "schedule": "0 3 * * *", "keep_last": 9,
            "enabled": True, "use_snapshot": True, "storage_id": store, "targets": ["agent:" + agent["id"]]}
    plan_id = s.call("POST", "/api/plans", plan)["id"]
    want1, snap1 = tree(SRC), s.backup(plan_id)
    step("Erste Sicherung fertig")

    if old:
        v = install(new)
        s = Server()
        s.login(password)
        assert s.get("/api/me")["version"] == v
        kept = next(p["plan"] for p in s.get("/api/plans") if p["plan"]["id"] == plan_id)
        for k, x in plan.items():
            assert kept[k] == x, f"Auftrag nach dem Update verändert: {k} = {kept[k]}"
        assert snap1 in [x["id"] for x in s.get("/api/snapshots")], "Sicherung nach dem Update weg"
        s.agent()
        s.call("POST", f"/api/agents/{agent['id']}/update")
        s.agent(v)
        step(f"Server und Agent auf {v} aktualisiert, Auftrag und Sicherung noch da")

    s.restore(snap1, want1, "zurueck1")
    step("Erste Sicherung zurückgespielt, alles gleich")

    s.call("PUT", "/api/server-backup", {"passphrase": PASS, "time": "02:15"})
    assert s.call("POST", "/api/server-backup/run")["ok"]
    with open(SRC + "/klein.txt", "a") as f:
        f.write(" und mehr")
    os.remove(SRC + "/ordner/007.txt")
    with open(SRC + "/neu.txt", "w") as f:
        f.write("neu")
    want2, snap2 = tree(SRC), s.backup(plan_id)
    s.restore(snap2, want2, "zurueck2")
    s.restore(snap1, want1, "zurueck3")
    s.wait_job(s.call("POST", f"/api/snapshots/{snap2}/verify")["job_id"])
    step("Folgesicherung: beide Stände stimmen, Prüfung bestanden")

    iso = s.call("GET", "/api/rescue/file/bastion-rescue-linux.iso", raw=True)
    menu = f"bastion.fp={s.get('/api/rescue-status')['fingerprint']}".encode()
    assert len(iso) > 50 << 20 and iso[0x8001:0x8006] == b"CD001" and menu in iso and b"@BASTION@" not in iso
    step("Rettungssystem heruntergeladen, Zertifikat des Servers ist eingetragen")

    # Die zweite Sicherung ist jünger als die Server-Sicherung
    sh("systemctl", "stop", "bastion-server")
    shutil.rmtree(DATA)
    sh("/usr/bin/bastion-server", "restore", "-from", STORE, "-data", DATA, env={**os.environ, "BASTION_RESTORE_PASSPHRASE": PASS})
    sh("systemctl", "start", "bastion-server")
    s = Server()
    s.login(password)
    s.agent()
    until("Neuere Sicherung übernommen", lambda: {snap1, snap2} <= {x["id"] for x in s.get("/api/snapshots")})
    s.restore(snap2, want2, "zurueck4")
    step("Server verloren und neu aufgebaut, Agent und Sicherungen wieder da")

    env = {**os.environ, "BASTION_FILE_PASSPHRASE": PASS}
    url = s.call("POST", f"/api/snapshots/{snap2}/export", {"passphrase": PASS})["url"]
    exported = WORK + "/export.bastion"
    with open(exported, "wb") as f:
        f.write(s.call("GET", url, raw=True))
    sh("/opt/bastion/bastion-agent", "check-file", exported, env=env)
    os.makedirs(WORK + "/usb")
    sh("/opt/bastion/bastion-agent", "backup-file", "--to", WORK + "/usb", "--path", SRC, env=env)
    offline = f"{WORK}/usb/{os.listdir(WORK + '/usb')[0]}"
    step("Exportiert und ohne Server gesichert")

    # Ganz neuer Server, der nichts vom alten weiß
    sh("/opt/bastion/bastion-agent", "uninstall")
    sh("apt-get", "purge", "-y", "-qq", "bastion-server")
    shutil.rmtree(DATA)
    shutil.rmtree(STORE)
    os.makedirs(STORE)
    install(new)
    s = setup(first_password())
    agent = s.enroll()
    head = {"X-Bastion-Passphrase": base64.b64encode(PASS.encode()).decode()}
    for n, file in enumerate((exported, offline)):
        had = {x["id"] for x in s.get("/api/snapshots")}
        s.wait_job(s.call("POST", f"/api/import-file?path={urllib.request.quote(file)}", head=head)["job_id"])
        snap, = {x["id"] for x in s.get("/api/snapshots")} - had
        s.restore(snap, want2, f"zurueck{5 + n}", agent_id=agent["id"])
    step("Beide Dateien auf einem neuen Server importiert und zurückgespielt, alles gleich")
    print("Praxistest bestanden")


def logs():
    for unit in "bastion-server", "bastion-agent":
        r = subprocess.run(["journalctl", "-u", unit, "-n", "60", "--no-pager"], capture_output=True, text=True)
        print(f"--- {unit}\n{r.stdout}", file=sys.stderr)


if __name__ == "__main__":
    if len(sys.argv) not in (2, 3):
        raise SystemExit(__doc__)
    if os.geteuid():
        raise SystemExit("Bitte als root ausführen")
    for p in DATA, "/opt/bastion", "/opt/bastion-server", WORK:
        if os.path.exists(p):
            raise SystemExit(f"{p} ist schon vorhanden. Der Test läuft nur auf einem System ohne Bastion.")
    try:
        main(*sys.argv[1:])
    except BaseException:
        logs()
        raise
