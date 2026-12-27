#!/bin/bash
# Installiert Pakete in der CI. Antwortet der Paketserver nicht, beginnt es neu,
# statt bis zum Ende des Laufs zu hängen.
for i in 1 2 3; do
  sudo timeout -k 10 80 bash -c 'o="-qq -o Acquire::Retries=3 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15 -o DPkg::Lock::Timeout=30"
    apt-get $o update && DEBIAN_FRONTEND=noninteractive apt-get $o -y install "$@"' - "$@" && exit
  echo "Versuch $i gescheitert" >&2
  sudo dpkg --configure -a
done
exit 1
