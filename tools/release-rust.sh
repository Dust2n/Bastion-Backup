#!/bin/bash
# Baut die Pakete der Rust-Version: tools/release-rust.sh 1.2.3 [Zielordner]
# Gleiche Namen, Ordner und Dienste wie bei Go: Ein Update stellt um.
# Braucht rustup, cargo-zigbuild mit Zig, mingw-w64, cmake, nasm, dpkg-deb und sudo, dazu die Pakete aus
# rescue/linux/build.sh. Den Server gibt es nur für Linux.
set -euo pipefail
cd "$(dirname "$0")/.."
v=${1:?Version fehlt} out=$(realpath -m "${2:-out}")
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+(\+[0-9A-Za-z.]+)?$ ]] || { echo "ungültige Version: $v" >&2; exit 1; }
rm -rf dist "$out"
mkdir -p "$out"
export BASTION_VERSION=$v SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
# Ältestes Linux für den Server: glibc 2.28, also ab Debian 10, Ubuntu 20.04
glibc=2.28 ziele=$(realpath -m "${CARGO_TARGET_DIR:-rust/target}")

baue() { # Plattform, Ziel, Teil, Befehl
  local ziel=${2%%.2*} datei=bastion-$3
  [[ $1 = windows-* ]] && datei+=.exe
  mkdir -p "dist/$1"
  # eigener Ordner je Programm, sonst warten die Läufe aufeinander
  local t=$ziele/paket/$1-$3
  (cd rust && CARGO_TARGET_DIR=$t CARGO_ZIGBUILD_CACHE_DIR=$t/zigbuild cargo "$4" --locked --release --target "$2" -p "bastion-$3")
  cp "$t/$ziel/release/$datei" "dist/$1/"
  echo "$v" > "dist/$1/VERSION"
}
# Der Agent läuft ohne jede Bibliothek, auch im Rettungssystem
laeufe=()
(cd rust && rustup show active-toolchain >/dev/null) # lädt den Compiler, bevor alle gleichzeitig danach greifen
baue linux-amd64 x86_64-unknown-linux-musl agent zigbuild & laeufe+=($!)
baue linux-arm64 aarch64-unknown-linux-musl agent zigbuild & laeufe+=($!)
baue windows-amd64 x86_64-pc-windows-gnu agent build & laeufe+=($!)
baue linux-amd64 x86_64-unknown-linux-gnu.$glibc server zigbuild & laeufe+=($!)
baue linux-arm64 aarch64-unknown-linux-gnu.$glibc server zigbuild & laeufe+=($!)
for l in "${laeufe[@]}"; do wait "$l"; done

# Rettungssystem für Windows und Linux, eines für beide Pakete
(sudo bash rescue/linux/build.sh --agent dist/linux-amd64/bastion-agent --out dist/medium > dist/medium.log 2>&1 || { tail -40 dist/medium.log; exit 1; }) &
medium=$!

# mdadm, smartctl, mkfs.xfs und mkfs.btrfs für die Festplatten des Servers, als
# einzelne Dateien ohne jede Bibliothek. Alle stehen unter der GPL, ihre Quellen liegen bei.
tools/werkzeuge.sh dist/werkzeuge
(cd dist/werkzeuge/quellen && tar cf "$out/bastion-$v-werkzeuge-quellen.tar" --sort=name --owner=0 --group=0 --mtime="@$SOURCE_DATE_EPOCH" *)

wait "$medium"
cat dist/medium/medium.json

for t in linux-amd64 linux-arm64 windows-amd64; do
  python3 -m zipfile -c "$out/bastion-$v-$t.zip" "dist/$t"/* README.md wiki.md
done

for a in amd64 arm64; do
  p=dist/deb-$a app=dist/deb-$a/opt/bastion-server
  install -Dm755 "dist/linux-$a/bastion-server" "$app/bastion-server"
  install -Dm644 "dist/linux-$a/VERSION" README.md wiki.md -t "$app"
  for t in linux-amd64 linux-arm64 windows-amd64; do
    install -Dm755 "dist/$t"/bastion-agent* -t "$app/agents/$t"
    install -Dm644 "dist/$t/VERSION" -t "$app/agents/$t"
  done
  install -Dm755 "dist/werkzeuge/$a"/* -t "$app/tools"
  install -m644 dist/werkzeuge/LIZENZEN.txt "$app/tools/"
  cp -r rescue "$app/"
  install -m644 dist/medium/{bastion-rescue-linux.iso,medium.json} "$app/rescue/linux/"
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
Depends: libc6 (>= $glibc)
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
