#!/usr/bin/env python3
"""Misst Go und Rust: Zeit, Rechenzeit und Speicher, je dreimal im Wechsel.

    sudo ./messen.py ORDNER-IM-RAM GO-AGENT GO-RESTORE RUST QUELLE...
"""
import os, shutil, statistics, subprocess, sys, time

base, goagent, gorestore, rust = map(os.path.abspath, sys.argv[1:5])
env = {**os.environ, "BASTION_FILE_PASSPHRASE": "nur-fuer-den-test"}


def run(*a):
    t = time.monotonic()
    p = subprocess.Popen(a, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    _, st, ru = os.wait4(p.pid, 0)
    if st:
        sys.exit(f"FEHLER {a}: {st}")
    return time.monotonic() - t, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024


def fresh(d):
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    return d


print(f"{'':34}{'Zeit s':>9}{'CPU s':>9}{'RAM MB':>9}")
for src in sys.argv[5:]:
    subprocess.run(["tar", "cf", "/dev/null", "--one-file-system", src], stderr=subprocess.DEVNULL)
    subprocess.run(f"find {src} -xdev -type f -print0 | xargs -0 cat > /dev/null", shell=True)  # in den Zwischenspeicher
    res = {}
    for _ in range(3):
        for name, b in (("Go", [goagent, "backup-file"]), ("Rust", [rust, "backup-file"])):
            d = fresh(f"{base}/{name}")
            res.setdefault(("sichern", name), []).append(run(*b, "--to", d, "--path", src))
        f = f"{base}/Go/" + os.listdir(f"{base}/Go")[0]
        size = {n: os.path.getsize(f"{base}/{n}/" + os.listdir(f"{base}/{n}")[0]) >> 20 for n in ("Go", "Rust")}
        for name, c, r in (("Go", [goagent, "check-file", f], [gorestore, f, base + "/z", "alles"]),
                           ("Rust", [rust, "check-file", f], [rust, "restore-file", f, "--to", base + "/z", "--full"])):
            res.setdefault(("prüfen", name), []).append(run(*c))
            shutil.rmtree(base + "/z", ignore_errors=True)
            res.setdefault(("zurück", name), []).append(run(*r))
        shutil.rmtree(base + "/z", ignore_errors=True)
    print(f"{src}: Datei Go {size['Go']} MiB, Rust {size['Rust']} MiB")
    for (what, name), v in sorted(res.items()):
        print(f"  {what:22}{name:10}" + "".join(f"{statistics.median(x):9.1f}" for x in zip(*v)))
