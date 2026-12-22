#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
SERVER={SERVER}
FP={FINGERPRINT}
AGENT_VERSION={AGENT}
rm -rf ergebnis bastion-rescue-linux-upload.tar.gz
chmod 755 bastion-agent build.sh
bash ./build.sh --server "$SERVER" --fingerprint "$FP" --agent ./bastion-agent --out ./ergebnis
printf '{"kind":"linux","server":"%s","fingerprint":"%s","agent":"%s","built":"%s"}\n' \
  "$SERVER" "$FP" "$AGENT_VERSION" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > ergebnis/bastion-rescue.json
tar -C ergebnis -czf bastion-rescue-linux-upload.tar.gz .
rm -rf ergebnis
echo
echo "Fertig: $(pwd)/bastion-rescue-linux-upload.tar.gz"
echo "In der Bastion-Weboberfläche unter Verwaltung → Rettungssysteme hochladen."
