#!/bin/bash
# Baut die Pakete der Rust-Version: tools/release-rust.sh 1.2.3 [Zielordner]
# Gleiche Namen, Ordner und Dienste wie bei Go: Ein Update stellt um.
# Braucht rustup, cargo-zigbuild mit Zig, mingw-w64, cmake, nasm, dpkg-deb und sudo, dazu die Pakete aus
# rescue/linux/build.sh. Den Server gibt es nur für Linux.
set -euo pipefail
cd "$(dirname "$0")/.."
v=${1:?Version fehlt} out=$(realpath -m "${2:-out}")
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+(\+[0-9A-Za-z.]+)?$ ]] || { echo "ungültige Version: $v" >&2; exit 1; }
rm -rf "$out"
mkdir -p "$out"
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}

# In der CI bauen mehrere Rechner die Programme, FERTIG=1 packt sie dann nur noch
if [ -z "${FERTIG:-}" ]; then
  rm -rf dist
  (cd rust && rustup show active-toolchain >/dev/null) # lädt den Compiler, bevor alle gleichzeitig danach greifen
  laeufe=()
  for p in "linux-amd64 agent" "windows-amd64 agent" "linux-amd64 server"; do
    tools/programm.sh "$v" $p & laeufe+=($!)
  done
  for l in "${laeufe[@]}"; do wait "$l"; done
  tools/werkzeuge.sh dist/werkzeuge
fi
chmod 755 dist/*/bastion-* dist/werkzeuge/amd64/*

# Rettungssystem für Windows und Linux
sudo bash rescue/linux/build.sh --agent dist/linux-amd64/bastion-agent --out dist/medium ${BASIS:+--basis "$BASIS"} > dist/medium.log 2>&1 ||
  { tail -40 dist/medium.log; exit 1; }
cat dist/medium/medium.json

# mdadm, smartctl, mkfs.xfs und mkfs.btrfs für die Festplatten des Servers, als
# einzelne Dateien ohne jede Bibliothek. Alle stehen unter der GPL, ihre Quellen liegen bei.
(cd dist/werkzeuge/quellen && tar cf "$out/bastion-$v-werkzeuge-quellen.tar" --sort=name --owner=0 --group=0 --mtime="@$SOURCE_DATE_EPOCH" *)

for t in linux-amd64 windows-amd64; do
  python3 -m zipfile -c "$out/bastion-$v-$t.zip" "dist/$t"/* README.md wiki.md
done

for a in amd64; do
  p=dist/deb-$a app=dist/deb-$a/opt/bastion-server
  install -Dm755 "dist/linux-$a/bastion-server" "$app/bastion-server"
  install -Dm644 "dist/linux-$a/VERSION" README.md wiki.md -t "$app"
  for t in linux-amd64 windows-amd64; do
    install -Dm755 "dist/$t"/bastion-agent* -t "$app/agents/$t"
    install -Dm644 "dist/$t/VERSION" -t "$app/agents/$t"
  done
  install -Dm755 "dist/werkzeuge/$a"/* -t "$app/tools"
  install -m644 dist/werkzeuge/LIZENZEN.txt "$app/tools/"
  cp -r rescue "$app/"
  install -m644 dist/medium/{bastion-rescue-linux.iso,medium.json} "$app/rescue/linux/"
  install -Dm644 dist/medium/pxe/* -t "$app/rescue/linux/pxe"
  find "$app/rescue" -type f -exec chmod 644 {} +
  find "$app/rescue" -name '*.sh' -exec chmod 755 {} +
  install -Dm644 packaging/deb/bastion-server.service -t "$p/usr/lib/systemd/system"
  install -Dm644 packaging/deb/default "$p/etc/default/bastion-server"
  mkdir -p "$p/usr/bin" "$p/DEBIAN"
  ln -s /opt/bastion-server/bastion-server "$p/usr/bin/bastion-server"
  (cd "$p" && find opt usr etc -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)
  install -m755 packaging/deb/{postinst,prerm,postrm} "$p/DEBIAN"
  echo /etc/default/bastion-server > "$p/DEBIAN/conffiles"
  cat > "$p/DEBIAN/control" <<EOF
Package: bastion-server
Version: $v
Architecture: $a
Maintainer: Bastion Backup
Installed-Size: $(du -sk --exclude=DEBIAN "$p" | cut -f1)
Depends: libc6 (>= 2.28)
Recommends: open-iscsi
Section: admin
Priority: optional
Homepage: https://github.com/Dust2n/Bastion-Backup
Description: Bastion Backup - zentraler Management-Server
 Selbst gehostete, zentral verwaltete Backup-Lösung für Windows- und
 Linux-Rechner: Weboberfläche, Zeitpläne, deduplizierendes und
 verschlüsseltes Repository, Verteilung und Updates der Agents,
 Image-Restore über Rettungssysteme (WinPE, Linux, PXE).
 .
 Der Server läuft als systemd-Dienst bastion-server. Einstellungen
 stehen in /etc/default/bastion-server, die Daten standardmäßig in
 /var/lib/bastion-server (bleiben beim Entfernen erhalten).
EOF
  chmod -R u=rwX,go=rX "$p"
  dpkg-deb -Zxz --root-owner-group --build "$p" "$out/bastion-server_${v}_$a.deb"
done
(cd "$out" && sha256sum -- *.deb *.zip *.tar > SHA256SUMS.txt)
