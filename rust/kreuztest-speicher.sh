#!/bin/bash
# Go und Rust arbeiten abwechselnd im selben Blockspeicher.
#   ./kreuztest-speicher.sh GO RUST
set -euo pipefail
d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
go=$(realpath "$1") rust=$(realpath "$2")
for paar in "$go $rust" "$rust $go"; do
  read -r a b <<<"$paar"
  s=$d/$(basename "$a")
  "$a" schreiben "$s" 0 4000 cache     # endet sauber, mit index.cache
  "$b" prüfen "$s" 0 4000
  "$b" schreiben "$s" 3000 6000        # die Hälfte ist schon da
  "$a" abbrechen "$s" 6000 7000        # wie nach einem Absturz
  "$b" prüfen "$s" 0 7000
  "$b" aufräumen "$s" 5500 7000 cache  # schreibt ein Pack neu
  "$a" prüfen "$s" 5500 7000
  "$a" aufräumen "$s" 6900 7000
  "$b" prüfen "$s" 6900 7000
done
echo "Kreuztest bestanden"
