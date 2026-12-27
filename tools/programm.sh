#!/bin/bash
# Baut ein Programm nach dist/: tools/programm.sh VERSION PLATTFORM agent|server
# PLATTFORM ist linux-amd64 oder windows-amd64, den Server gibt es nur für Linux.
set -euo pipefail
cd "$(dirname "$0")/.."
v=$1 plattform=$2 teil=$3 datei=bastion-$3 befehl=zigbuild
case $plattform-$teil in
  # Ohne jede Bibliothek, der Agent läuft auch im Rettungssystem
  linux-amd64-agent) ziel=x86_64-unknown-linux-musl ;;
  # Ältestes Linux für den Server: glibc 2.28, also ab Debian 10, Ubuntu 20.04
  linux-amd64-server) ziel=x86_64-unknown-linux-gnu.2.28 ;;
  windows-amd64-agent) ziel=x86_64-pc-windows-gnu befehl=build datei+=.exe ;;
  *) echo "unbekannt: $plattform $teil" >&2; exit 1 ;;
esac
export BASTION_VERSION=$v SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
# Eigener Ordner je Programm, sonst warten gleichzeitige Läufe aufeinander
export CARGO_TARGET_DIR=$(realpath -m "${CARGO_TARGET_DIR:-rust/target}")/paket/$plattform-$teil
export CARGO_ZIGBUILD_CACHE_DIR=$CARGO_TARGET_DIR/zigbuild
(cd rust && cargo $befehl --locked --release --target "$ziel" -p "bastion-$teil")
mkdir -p "dist/$plattform"
cp "$CARGO_TARGET_DIR/${ziel%%.2*}/release/$datei" "dist/$plattform/"
echo "$v" > "dist/$plattform/VERSION"
