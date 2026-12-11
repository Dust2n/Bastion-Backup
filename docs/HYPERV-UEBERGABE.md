# Übergabe: Hyper-V-Agent (Zweig `feature/hyperv-agent`)

Stand 11.12.2026. Diese Notiz ist zum Weiterarbeiten gedacht und wird vor dem Merge entfernt.

## Ziel
1. Laufende VMs eines Hyper-V-Hosts mit Bastion sichern (Agent auf dem Host).
2. Darauf aufbauend: Migration von VMware nach Hyper-V. Hyper-V-Host-Agent und Bastion-Image-Restore dienen dabei als Ziel.

## Was fertig ist
- Neue Backup-Art `vm` (`proto.KindVM`), in der Weboberfläche als Plan-Art „Hyper-V-VMs“. Die VMs werden per Namen ausgewählt, eine leere Liste bedeutet alle.
- `internal/hyperv`: Schnittstelle `Host` und `Checkpoint`, Windows-Implementierung (PowerShell/WMI und `virtdisk.dll`) sowie `MemoryHost` für Tests.
  - Pro VM wird ein Recovery-Checkpoint angelegt. Zuerst wird ein anwendungskonsistenter Checkpoint versucht (VSS im Gast, Copy-Modus). Klappt das nicht, wird absturzkonsistent gesichert und eine Warnung ins Backup geschrieben.
  - Den Checkpoint findet das Skript über den WMI-Auftrag. Die eingefrorene Disk ist der Parent der neuen `.avhdx`.
  - Die eingefrorene Disk wird schreibgeschützt eingebunden und in festen 1-MiB-Blöcken gelesen. Unveränderte Blöcke ergeben dieselben Chunks.
  - Bleibt ein Checkpoint nach einem Abbruch übrig, entfernt ihn der nächste Lauf. Die Merkdatei dafür ist `hyperv-checkpoints.json` im Agent-Statusordner.
- Speicherformat: Jede VM wird ein Volume (`FS: "hyperv"`) mit `vm.json` (Hardware-Daten) und `disks/<controller><nr>-<platz>_<name>.raw`.
- Datei-Wiederherstellung von VM-Volumes läuft über `fsx.PlainWriter` (Rohdaten, auch unter Windows). Ein Zielordner muss angegeben werden.
- Tests: `TestVMBackupEndToEnd` (in `internal/server`, mit echtem Server und Agent sowie simuliertem Hyper-V-Host).

## Real getestet
Getestet auf Windows Server 2025 mit Hyper-V (verschachtelt unter Proxmox) und zwei Test-VMs ohne Gast-OS:
- **Laufende VM:** fällt korrekt auf absturzkonsistent zurück.
- **Ausgeschaltete VM:** wird als „offline“ gesichert.
- **Übertragung:** erster Lauf 4 GiB gelesen, 64,8 MiB übertragen; zweiter Lauf 6,7 KiB übertragen.
- **Wiederherstellung:** Die wiederhergestellten Disks sind SHA-256-gleich mit dem direkten Lesen, GPT und NTFS sind intakt.

Noch **nicht** getestet: der anwendungskonsistente Pfad mit echtem Windows-Gast.

## Nächste Schritte
1. Test-VM mit echtem Windows-Gast auf dem Hyper-V-Host, um den anwendungskonsistenten Checkpoint zu prüfen.
2. Resilient Change Tracking: ab dem zweiten Lauf nur geänderte Blöcke lesen. Dafür den Checkpoint in einen Referenzpunkt umwandeln statt ihn zu löschen, und `QueryChangesVirtualDisk` nutzen.
3. Wiederherstellung als VM: VHDX aus den Blöcken schreiben und die VM aus `vm.json` anlegen (`New-VM`, Netzwerkkarten, Secure Boot).
4. vTPM-Schlüssel (`.vmgs`) sichern. Bisher gibt es dafür nur eine Warnung.
5. Danach die Migration VMware → Hyper-V: optional vCenter-Anbindung über `govmomi`, Nacharbeiten im Gast (VMware Tools entfernen, Treiber, IP übernehmen).

## Hinweise
- `govulncheck` in der CI schlägt bei neuen Go-Sicherheitsmeldungen an. Abhilfe: Go-Version in `go.mod` und betroffene Module anheben.
- Für schnelle Tests auf einem echten Host hat sich ein kleines Prüfprogramm bewährt: `hyperv.New()` → `List` → `Checkpoint` → `Open` → `Release`, mit SHA-256 der gelesenen Disk. Es ist nicht im Repo.
- Gastbefehle über `qm guest exec` brechen nach 120 s ab. Lange Vorgänge im Gast, etwa die Installation der Hyper-V-Rolle, deshalb losgelöst starten und das Ergebnis in eine Datei schreiben.
