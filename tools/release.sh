#!/bin/bash
# Baut alle Pakete einer Version: tools/release.sh 1.2.3 [Zielordner]
# Läuft in der CI und genauso von Hand. Den Windows-Installer baut nur release.ps1.
set -euo pipefail
cd "$(dirname "$0")/.."
v=${1:?Version fehlt} out=${2:-out}
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+(\+[0-9A-Za-z.]+)?$ ]] || { echo "ungültige Version: $v" >&2; exit 1; }
# Nie Dateien einer früheren Version mit ausliefern
rm -rf dist "$out"
mkdir -p "$out"
export CGO_ENABLED=0 SOURCE_DATE_EPOCH
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)
for t in linux-amd64 linux-arm64 windows-amd64; do
  ext=; [[ $t = windows-* ]] && ext=.exe
  mkdir -p "dist/$t"
  echo "$v" > "dist/$t/VERSION"
  for c in agent server; do
    GOOS=${t%-*} GOARCH=${t#*-} go build -trimpath -ldflags "-s -w -X bastion/internal/proto.Version=$v" -o "dist/$t/bastion-$c$ext" "./cmd/bastion-$c"
  done
  python3 -m zipfile -c "$out/bastion-$v-$t.zip" "dist/$t"/* README.md wiki.md
done
for a in amd64 arm64; do
  go run ./tools/mkdeb -version "$v" -arch "$a" -dist dist -out "$out"
done
(cd "$out" && sha256sum -- *.deb *.zip > SHA256SUMS.txt)
