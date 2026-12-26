"""Gemeinsames der Servertests: startet Server und Agents in einem eigenen Ordner."""
import json, os, signal, subprocess, sys, urllib.error, urllib.request

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tools"))
import praxistest as p

root, server, go_agent = map(os.path.abspath, sys.argv[1:4])
go_server = os.path.abspath(sys.argv[4]) if len(sys.argv) > 4 else None
os.makedirs(root)
p.WORK, p.DATA = root, root + "/server"
p.SRC, p.STORE = root + "/daten", root + "/speicher"
running = []


def port(n):
    global PORT
    PORT = n
    p.BASE = f"https://127.0.0.1:{n}"


def start(name, *cmd, **env):
    log = open(f"{root}/{name}.log", "a")
    x = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=log, stderr=log, env={**os.environ, **env})
    running.append(x)
    return x


def stop(x, sig=signal.SIGTERM, wait=20):
    x.send_signal(sig)
    running.remove(x)
    return x.wait(wait)


def start_server(program=server, *more):
    return start("server", program, "-data", p.DATA, "-listen", f":{PORT}", *more)


def start_agent(home="agent"):
    return start(home, go_agent, "run", BASTION_HOME=f"{root}/{home}")


def enroll(s, home="agent"):
    """Bindet den Agent an und liefert den Befehl dazu."""
    t = s.call("POST", "/api/tokens", {"label": "Test", "days": 1, "uses": 1})
    cmd = t["commands"]["linux"].split()
    fingerprint = cmd[cmd.index("--fingerprint") + 1].rstrip(";")
    cmd = [go_agent, "enroll", "--server", p.BASE, "--token", t["token"], "--fingerprint", fingerprint]
    p.sh(*cmd, env={**os.environ, "BASTION_HOME": f"{root}/{home}"})
    return cmd


def refused(code, s, method, path, body=None, head=None):
    """Die Anfrage muss mit diesem Code scheitern. Liefert den Text."""
    req = urllib.request.Request(p.BASE + path, method=method, headers={"X-Bastion": "1", **(head or {})},
                                 data=None if method == "GET" else json.dumps(body or {}).encode())
    try:
        s.web.open(req, timeout=30)
    except urllib.error.HTTPError as e:
        text = e.read().decode()
        assert e.code == code, f"{method} {path}: {e.code} statt {code}: {text}"
        return text
    raise SystemExit(f"FEHLER: {method} {path} wurde nicht abgelehnt")


def job(s, want, id, seconds=90):
    j = p.until(f"Auftrag {id} {want}", lambda: (j := s.get(f"/api/jobs/{id}"))["status"] in ("success", "failed", "canceled") and j, seconds)
    assert j["status"] == want, f"{j['status']} statt {want}: {j['message']}\n{j['log']}"
    return j


def run(main):
    try:
        main()
    finally:
        for x in running:
            x.kill()
