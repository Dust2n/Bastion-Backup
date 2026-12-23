#!/usr/bin/env python3
"""Kreuztest: Go und Rust lesen gegenseitig ihre Exportdateien.

    sudo ./kreuztest.py ORDNER GO-AGENT GO-RESTORE RUST

Legt in ORDNER einen Testbaum mit allem an, was Linux an Dateien kennt,
und vergleicht nach jeder Wiederherstellung Inhalt, Rechte, Besitzer,
erweiterte Attribute, Verknüpfungen und Zeiten.
"""
import hashlib, os, random, shutil, socket, stat, subprocess, sys

base, goagent, gorestore, rust = map(os.path.abspath, sys.argv[1:])
src, env = base + "/quelle", {**os.environ, "BASTION_FILE_PASSPHRASE": "nur-fuer-den-test"}


def build():
    rnd = random.Random(7)
    os.umask(0)
    os.makedirs(src + "/tief/" + "/".join("abcdefgh"))
    def f(name, data, mode=0o644, uid=0, gid=0):
        with open(f"{src}/{name}", "wb") as h:
            h.write(data)
        os.chown(f"{src}/{name}", uid, gid)
        os.chmod(f"{src}/{name}", mode)
    for n in (0, 1, 4095, 4096, 4097, 256 << 10, (256 << 10) + 1, 1 << 20, 4 << 20, (4 << 20) + 1):
        f(f"groesse-{n}", rnd.randbytes(n))
    f("gross-zufall.bin", rnd.randbytes(60 << 20))
    f("gross-text.log", b"".join(b"%08d Zeile mit Text\n" % i for i in range(1_500_000)))
    f("doppelt.bin", open(src + "/gross-zufall.bin", "rb").read())
    with open(src + "/loch.img", "wb") as h:
        h.truncate(50 << 20)
        h.seek(20 << 20)
        h.write(b"mitten drin")
    f("suid", b"#!/bin/true\n", 0o4755)
    f("sgid", b"x", 0o2755, 1000, 1000)
    f("niemand", b"geheim", 0o000, 65534, 65534)
    f("tief/a/b/c/d/e/f/g/h/unten.txt", b"unten")
    for n in ("Grün & <Blau> \"x\".txt", "Leer zeichen", "Zeile\nneu", "日本語", "-rf", "a\\b", "[1]*?", "e\u0301"):
        f(n, n.encode())
    os.link(src + "/gross-text.log", src + "/hart.log")
    os.link(src + "/groesse-1", src + "/tief/a/hart-1")
    os.symlink("groesse-1", src + "/link")
    os.symlink("/gibt/es/nicht", src + "/link-tot")
    os.symlink("tief", src + "/link-ordner")
    os.lchown(src + "/link", 1000, 1000)
    os.mkfifo(src + "/pipe", 0o620)
    os.mknod(src + "/null", 0o666 | stat.S_IFCHR, os.makedev(1, 3))
    os.mknod(src + "/platte", 0o660 | stat.S_IFBLK, os.makedev(259, 70000))
    os.mkdir(src + "/klebrig", 0o1777)
    os.mkdir(src + "/zu", 0o000)
    f("zu/drin", b"drin")
    f("cap", b"x", 0o755)
    subprocess.run(["setcap", "cap_net_raw+ep", src + "/cap"], check=True)
    os.setxattr(src + "/groesse-1", "user.notiz", b"\x00\xff binaer")
    os.setxattr(src + "/groesse-1", "user.leer", b"")
    subprocess.run(["setfacl", "-m", "u:1000:rwx", src + "/groesse-4096"], check=True)
    subprocess.run(["setfacl", "-d", "-m", "g:1000:rx", src + "/klebrig"], check=True)
    for i in range(3000):
        if i % 100 == 0:
            os.mkdir(f"{src}/viele-{i // 100}")
        f(f"viele-{i // 100}/{i}", rnd.randbytes(rnd.choice((10, 300, 5000, 20000))))
    os.utime(src + "/groesse-1", ns=(1, 1234567890123456789))
    os.utime(src + "/groesse-0", ns=(-5_500_000_000, -1_500_000_001))
    os.utime(src + "/tief/a", ns=(10**18, 10**18 + 1))
    os.utime(src + "/link", ns=(5, 7), follow_symlinks=False)


def listing(root):
    out, inodes = {}, {}
    def one(p, rel):
        st = os.lstat(p)
        e = [oct(st.st_mode), st.st_uid, st.st_gid, st.st_mtime_ns, st.st_rdev,
             sorted((k, os.getxattr(p, k, follow_symlinks=False)) for k in os.listxattr(p, follow_symlinks=False))]
        if not stat.S_ISDIR(st.st_mode):
            if not stat.S_ISLNK(st.st_mode):  # readlink ändert sie
                e.append(("atime", st.st_atime_ns))
            e.append(("erster Name", inodes.setdefault(st.st_ino, rel)))
        if stat.S_ISREG(st.st_mode):
            with open(os.open(p, os.O_RDONLY | os.O_NOATIME), "rb") as h:
                e.append(hashlib.file_digest(h, "sha256").hexdigest())
        if stat.S_ISLNK(st.st_mode):
            e.append(os.readlink(p))
        out[rel] = e
        if stat.S_ISDIR(st.st_mode):
            for n in sorted(os.listdir(p)):
                one(p + "/" + n, (rel + "/" + n).lstrip("/"))
    one(root, "")
    return out


def run(*a):
    r = subprocess.run(a, env=env, capture_output=True, text=True)
    if r.returncode:
        sys.exit(f"FEHLER {a}\n{r.stdout}{r.stderr}")


shutil.rmtree(src, ignore_errors=True)
build()
want, files = listing(src), {}
for name, cmd in (("go", [goagent, "backup-file"]), ("rust", [rust, "backup-file"])):
    d = f"{base}/{name}"
    shutil.rmtree(d, ignore_errors=True)
    os.mkdir(d)
    run(*cmd, "--to", d, "--path", src)
    files[name] = d + "/" + os.listdir(d)[0]
    print(f"{name} schreibt {os.path.getsize(files[name])} Byte")
bad = 0
for name, f in files.items():
    run(goagent, "check-file", f)
    run(rust, "check-file", f)
    for reader, cmd in (("go", [gorestore, f, base + "/ziel", "alles"]), ("rust", [rust, "restore-file", f, "--to", base + "/ziel", "--full"])):
        shutil.rmtree(base + "/ziel", ignore_errors=True)
        run(*cmd)
        got = listing(base + "/ziel")
        diff = [k for k in want.keys() | got.keys() if want.get(k) != got.get(k)]
        bad += len(diff)
        print(f"{name} schreibt, {reader} liest: {len(want)} Einträge, {len(diff)} Abweichungen")
        for k in sorted(diff)[:8]:
            print("  ", repr(k), "\n     soll", want.get(k), "\n     ist ", got.get(k))


def refuses(what, *a, **e):
    global bad
    r = subprocess.run(a, env={**env, **e}, capture_output=True, text=True)
    msg = r.stderr.strip().splitlines()[-1:] or ["-"]
    ok = r.returncode == 1 and "panicked" not in r.stderr
    bad += not ok
    print(f"{what}: {'abgelehnt' if ok else 'NICHT ERKANNT'} ({msg[0]})")


whole = open(files["go"], "rb").read()
refuses("falsches Passwort", rust, "check-file", files["go"], BASTION_FILE_PASSPHRASE="falsch-falsch-falsch")
for what, data in [("abgeschnitten", whole[:-5]), ("halbe Datei", whole[:len(whole) // 2]), ("nur Kopf", whole[:92]), ("leer", b""),
                   ("fremde Datei", b"x" * 5000)] + [
                   (f"Bit gekippt bei {i}", whole[:i] + bytes([whole[i] ^ 1]) + whole[i + 1:])
                   for i in (20, 60, 100, 5000, len(whole) // 2, len(whole) - 25, len(whole) - 100, len(whole) - 200_000)]:
    with open(base + "/kaputt", "wb") as h:
        h.write(data)
    refuses(what, rust, "check-file", base + "/kaputt")
os.remove(base + "/kaputt")
sys.exit(bad > 0)
