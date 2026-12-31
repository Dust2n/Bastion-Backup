# Übergabe: Hyper-V-Agent (Zweig `feature/hyperv-agent`)

Stand 11.12.2026 abends. Diese Notiz ist zum Weiterarbeiten gedacht und wird vor dem Merge entfernt.

## Ziel
1. Laufende VMs eines Hyper-V-Hosts mit Bastion sichern (Agent auf dem Host).
2. Darauf aufbauend: Migration von VMware nach Hyper-V. Hyper-V-Host-Agent und Bastion-Image-Restore dienen dabei als Ziel.

## Was fertig ist
- Neue Backup-Art `vm` (`proto.KindVM`), in der Weboberfläche als Plan-Art „Hyper-V-VMs“. Die VMs werden per Namen ausgewählt, eine leere Liste bedeutet alle.
- `internal/hyperv`: Schnittstelle `Host` und `Checkpoint`, Windows-Implementierung (PowerShell/WMI und `virtdisk.dll`) sowie `MemoryHost` für Tests.
  - Pro VM wird ein Recovery-Checkpoint angelegt. Zuerst wird ein anwendungskonsistenter Checkpoint versucht (VSS im Gast, Copy-Modus). Klappt das nicht, wird absturzkonsistent gesichert und eine Warnung ins Backup geschrieben.
  - Den Checkpoint findet das Skript über den WMI-Auftrag. Die eingefrorene Disk ist der Parent der neuen `.avhdx`.
  - Die eingefrorene Disk wird schreibgeschützt eingebunden und in festen 1-MiB-Blöcken gelesen. Unveränderte Blöcke ergeben dieselben Chunks.
  - Bleibt ein Checkpoint nach einem Abbruch oder einer Live-Migration übrig, entfernt ihn der Agent des Hosts, auf dem die VM gerade läuft. Dafür liegt während des Backups `bastion-checkpoint-<ID>.json` neben der ersten Platte der VM, exklusiv geöffnet: Lässt sich die Datei öffnen, liest niemand mehr. Zusätzlich steht der Checkpoint in `hyperv-checkpoints.json` im Agent-Statusordner.
- Speicherformat: Jede VM wird ein Volume (`FS: "hyperv"`) mit `vm.json` (Hardware-Daten) und `disks/<controller><nr>-<platz>_<name>.raw`.
- Datei-Wiederherstellung von VM-Volumes läuft über `fsx.PlainWriter` (Rohdaten, auch unter Windows). Ein Zielordner muss angegeben werden.
- VMs einzeln in der Weboberfläche: Der Agent meldet alle 5 Minuten die VMs seines Hosts (`AgentInfo.VMs`, Tabelle `vms`). Unter **Rechner** stehen sie eingerückt unter ihrem Host. Jede VM hat eine eigene Seite (`#/agents/<id>/vms/<vm-id>`) mit Hardware, Festplatten, Netzwerk, ihren Backups und „Jetzt sichern“. Die Backups einer VM ermittelt der Server aus den Volumes der VM-Backups (`Volume.Root` = VM-ID), deshalb erscheinen auch ältere Backups. Eine vom Host entfernte VM bleibt sichtbar, solange sie Backups hat.
- Einzelne VM sichern: `POST /api/agents/{id}/backup` mit `{"vms": ["name"]}`. Das Backup läuft ohne Plan und am Standard-Speicherort, die Aufbewahrung der Pläne bleibt unberührt.
- Verteilung: Rolle „Hyper-V-Host“ unter **Agent-Verteilung**. Es werden nur VM-Pläne angeboten, und die Vorab-Prüfung prüft die Hyper-V-Rolle (WinRM: `Get-Service vmms`, SMB: Dienststeuerung).
- **Wiederherstellung als VM** (Auftrag `restore_vm`, `POST /api/snapshots/{id}/restore-vm`, Ziele unter `GET /api/vm-targets`): legt eine VM aus dem Backup neu an. Die Blöcke gehen direkt in die neue Platte, ohne Zwischendatei, Null-Blöcke werden übersprungen. Ziel-Schnittstelle `hyperv.Target`/`Build`/`DiskWriter`:
  - Hyper-V (`internal/hyperv/target_windows.go`): dynamische VHDX mit 1-MiB-Blöcken, per `Mount-VHD` eingebunden und offline geschaltet, dann über `\\.\PhysicalDriveN` beschrieben. Danach `New-VM` mit CPU, RAM (auch dynamisch), Platten an den Original-Controllern, Netzwerkkarten (Switch wählbar, sonst ohne Verbindung; MAC und VLAN optional), Secure Boot samt Vorlage, Startplatte, neues vTPM falls vorhanden.
  - Proxmox VE (`internal/proxmox`): Der Linux-Agent auf dem Proxmox-Host erkennt `qm` und meldet Speicher und Bridges. `qm create` (Gen 2: q35, OVMF, EFI-Disk mit Microsoft-Schlüsseln bei Secure Boot), Volumes per `pvesm alloc` exakt in Originalgröße, beschrieben über `pvesm path`. Windows: SATA und e1000, weil die VirtIO-Treiber fehlen. Linux: VirtIO-SCSI und virtio-net. Speichertypen lvmthin, zfspool, lvm, dir, nfs, cifs, btrfs (rbd nicht, weil es kein lokales Gerät ist). Scheitert ein Schritt nach `qm create`, wird die VM samt Volumes zerstört, vorher nichts.
  - Der Agent des Ziel-Hosts darf das Backup eines anderen Rechners lesen, solange sein `restore_vm`-Auftrag läuft (wie bei `restore_files`). Der Auftrag läuft am Speicherort des Backups.
  - Weboberfläche: „Als VM“ an jedem Backup auf der VM-Seite und „<VM> als VM wiederherstellen“ in der Backup-Ansicht. Dialog mit Ziel-Host, Name, Ordner bzw. Speicher, Netzwerk, VM-ID, Gastsystem, MAC übernehmen, Starten. Nur für Admins.
- **VM über das Rettungsmedium** (USB, ISO, PXE): Die Platten einer VM aus dem Backup werden roh auf die Datenträger eines beliebigen Rechners oder einer leeren VM geschrieben, also auch auf andere Hardware oder einen fremden Hypervisor.
  - Server: `POST /api/snapshots/{id}/restore-image` mit `{"mode":"media","volume":"<VM>"}`. Bei VM-Backups ist nur `media` erlaubt („live“ würde den Hyper-V-Host überschreiben). `RestoreInfo.Volume` sagt dem Rettungssystem, welche VM es schreiben soll.
  - Rettungssystem (`internal/rescue/vm.go`): liest `vm.json` und schlägt für jede Platte einen Datenträger vor (Startplatte zuerst; weitere Platten mit Esc überspringbar; der Datenträger muss mindestens so groß sein). Vor dem Schreiben warnt es, wenn die Firmware nicht passt (Gen 2 braucht UEFI, Gen 1 BIOS). Null-Blöcke werden verworfen statt geschrieben. Auf einem größeren Datenträger löscht es alte Reste hinter der Kopie und am Ende und verschiebt das Backup-GPT ans Ende (`sgdisk -e`, nur bei GPT).
  - Verwerfen unter Linux (`raw_linux.go`): zuerst `fallocate(PUNCH_HOLE)`, das garantiert Nullen, braucht aber WRITE ZEROES, was ATA/SATA-Platten fehlt. Dann TRIM (`BLKDISCARD`): Der Bereich wird zurückgelesen und nur überschrieben, wo noch Daten stehen. Erst wenn auch das nicht geht, werden Nullen geschrieben. WinPE (`raw_windows.go`): `diskpart clean`, Datenträger offline, dann `\\.\PhysicalDriveN`. Nullen werden dort geschrieben.
  - Menü „Backup auswählen“: Neben Image-Backups des eigenen Betriebssystems erscheinen VM-Backups aller Hosts. Bei mehreren VMs fragt es nach der VM.
  - Weboberfläche: Im Dialog „Als VM wiederherstellen“ steht als Ziel zusätzlich „Rettungsmedium (USB, ISO, PXE)“. Es erzeugt einen Code, auch wenn kein Hyper-V- oder Proxmox-Ziel verbunden ist.
- Tests: `TestVMBackupEndToEnd` (in `internal/server`, mit echtem Server und Agent sowie simuliertem Hyper-V-Host).

## Real getestet
Getestet auf Windows Server 2025 mit Hyper-V (verschachtelt unter Proxmox) und zwei Test-VMs ohne Gast-OS:
- **Laufende VM:** fällt korrekt auf absturzkonsistent zurück.
- **Ausgeschaltete VM:** wird als „offline“ gesichert.
- **Übertragung:** erster Lauf 4 GiB gelesen, 64,8 MiB übertragen; zweiter Lauf 6,7 KiB übertragen.
- **Wiederherstellung:** Die wiederhergestellten Disks sind SHA-256-gleich mit dem direkten Lesen, GPT und NTFS sind intakt.

**Anwendungskonsistent mit echtem Windows-Gast** (11.12.2026, pve04: HV01 = VM 380, Gast GUEST01 = Windows Server 2025, Gen 2, 100-GiB-VHDX, 18 GiB belegt, Server und Agent lokal auf HV01):
- Beide Läufe melden „Checkpoint erstellt (anwendungskonsistent)“, Hyper-V führt ihn als Recovery-Checkpoint. Danach ist er jeweils wieder entfernt.
- Erster Lauf: 100 GiB gelesen, 8,4 GiB übertragen, knapp 12 Minuten.
- Zweiter Lauf (Gast lief weiter): 100 GiB gelesen, 450 MiB übertragen, 8 Minuten. Ohne Change Tracking wird jedes Mal die ganze Platte gelesen, das kostet hier die Zeit.
- Dabei gefunden und behoben: Die Fortschrittsanzeige zählte jede Platte doppelt (Größe aus `List` plus die vom Checkpoint gelesene), der Auftrag zeigte 200 statt 100 GiB. `MemoryHost` liefert Checkpoint-Platten jetzt wie Hyper-V ohne Größe, der E2E-Test prüft die Gesamtgröße.

Ebenfalls auf HV01 getestet (Version 0.4.1-hv.3): Der Agent meldet GUEST01 mit Zustand, Hardware, 100 GiB und seinen Backups. Das Einzel-Backup „nur GUEST01“ lief anwendungskonsistent und ohne Plan (99,6 MiB neu). Die Vorab-Prüfung mit Rolle Hyper-V-Host meldet die Rolle über WinRM und SMB.

**Bootfähigkeit auf anderer Hardware** (12.12.2026, 0.4.1+hv7, ohne Agent im Gast): Backup von GUEST01 auf einen Bastion-Server unter Ubuntu 26.04 (Debian-Paket, VM 381 BASTION-U01), Agent auf HV01 über die Weboberfläche verteilt (Rolle Hyper-V-Host, WinRM). Das Backup lief anwendungskonsistent: 100 GiB gelesen, 8,6 GiB übertragen, etwa 10 Minuten. Dateiwiederherstellung des VM-Volumes auf einen Linux-Agent (6 Minuten, Rohdisk sparse mit 15 GB statt 100 GiB), danach von Hand mit `qemu-img` weiterverarbeitet:
- **Neue Proxmox-VM** (q35, OVMF mit Secure Boot und Microsoft-Schlüsseln, Platte an SATA, e1000): Windows startet bis zum Sperrbildschirm, ohne Eingriff und ohne VirtIO-Treiber.
- **Neue Hyper-V-VM** (Gen 2, Secure Boot MicrosoftWindows, VHDX aus `qemu-img convert -O vhdx -o subformat=dynamic`): Windows startet, Heartbeat OK, gleicher Rechnername und gleiche Version wie das Original.

Dabei gelernt:
- Hyper-V nimmt keine Sparse-Dateien als virtuelle Platte (0xC03A001A, auch nicht für `Convert-VHD`). Eine Rohdisk muss erst in eine VHDX geschrieben werden.
- Unter Windows ist eine wiederhergestellte Sparse-Rohdisk eine Falle: Kurz nach der Wiederherstellung war der gesamte freie Platz des Volumes als „reserviert“ belegt (`fsutil volume diskfree`). Wahrscheinlich hatte ein Scanner die Datei per Speicherabbild geöffnet, nachgewiesen ist das nicht. Auf E: wäre damit die laufende GUEST01 stehen geblieben. Unter Linux (ext4) tritt das nicht auf.
- Eine dynamische VHDX belegt Speicher in Blöcken von 32 MiB. Beim blockweisen Hineinschreiben einer verstreut belegten NTFS-Platte wächst sie deutlich über die Datenmenge hinaus. `-BlockSizeBytes 1MB` hilft.
- Ziel deshalb: „Wiederherstellung als VM“ schreibt direkt eine VHDX (Hyper-V) bzw. qcow2/raw (Proxmox) aus den Blöcken, ohne Zwischendatei.

**Wiederherstellung als VM, echt getestet** (12.12.2026, 0.4.1+hv8): Über die Weboberfläche bzw. API des Ubuntu-Servers aus dem GUEST01-Backup die VM GUEST01-VM auf HV01 angelegt. Nach 7 Minuten fertig: 100 GiB gelesen, 14,4 GiB geschrieben, VHDX 14,4 GB. Windows startet, Heartbeat OK, Einstellungen wie im Original. Browsertest von VM-Seite, Backup-Ansicht und Dialog ohne JavaScript-Fehler.

**VM über das Rettungsmedium, echt getestet** (12.12.2026, 0.4.1+hv10/hv11): Linux-Rettungs-ISO auf dem Ubuntu-Server mit `rescue/linux/build.sh` gebaut. Leere Proxmox-VM 383 (q35, OVMF, 100-GiB-Platte an SATA, als Sparse-Datei über ein Loop-Device) vom ISO gestartet, Code aus `restore-image` eingegeben, Datenträger gewählt, mit JA bestätigt. Nach 8 min 19 s fertig, belegt sind 12,2 GiB statt 100 GiB. Danach startet Windows von der Platte bis zum Sperrbildschirm. Auch das Menü „Backup auswählen“ mit Admin-Anmeldung zeigt im Linux-Rettungssystem den Windows-Host HV01 mit seinem Hyper-V-Backup und legt den Auftrag samt VM an.

Dabei gefunden und behoben:
- **DHCP im Linux-Rettungssystem ging nie:** Debians `dhclient` kennt `-timeout` nicht, es gab nur die Hilfe aus und brach ab. Das betraf das init-Skript und das Netzwerkmenü, also auch Image-Restores. Jetzt läuft `timeout 40 dhclient -1`.
- Der erste Lauf schrieb echte Nullen, weil `PUNCH_HOLE` auf SATA nicht geht. Eine thin provisionierte Zielplatte wäre auf volle Größe gewachsen. Daher der TRIM-Weg mit Rückleseprüfung (siehe oben).
- Achtung beim Testen: Nach dem ersten Windows-Start steht der „Windows Boot Manager“ in den EFI-Variablen vor dem CD-Laufwerk, die VM startet dann trotz Proxmox-Boot-Reihenfolge Windows. Für einen weiteren ISO-Start die Platte abhängen.

Offen: Ein Rettungsauftrag, dessen Rechner beim Schreiben ausgeschaltet wird, bleibt auf „läuft“ stehen (betrifft auch Image-Restores). Auch „Abbrechen“ hilft nicht: Es setzt nur `cancel=1`, und das holt niemand mehr ab. Abhilfe: Zeitpunkt der letzten Fortschrittsmeldung in `jobs` speichern und Rettungsaufträge ohne Meldung nach z. B. 15 Minuten als fehlgeschlagen beenden bzw. sofort abbrechen lassen. Das WinPE-Rettungssystem ist mit VM-Backups noch nicht echt getestet.

Das Proxmox-Ziel ist seit 13.12.2026 auf einem echten (verschachtelten) Proxmox VE getestet, siehe `docs/PROXMOX.md`. Ebenfalls offen: die Verteilung auf einen zweiten Hyper-V-Host.

Browsertest (12.12.2026, 0.4.1-hv.5): Edge headless auf HV01, per Debug-Schnittstelle (CDP) gesteuert, meldet sich an und öffnet Übersicht, Rechner, Host, VM-Seite, Backup mit `?vol=`, Verteilung, Pläne und Aufträge, ohne JavaScript-Fehler. Edge startet nur unter einem Benutzerkonto (als SYSTEM Exit 1002), deshalb als geplante Aufgabe unter HV01\Administrator. Gefunden und behoben: Parameter `vol` in `pageSnapshot` kollidierte mit einer Konstanten gleichen Namens (Syntaxfehler, Weboberfläche blieb weiß), und `replaceChildren` mit einem Array ließ die Planliste der Rolle Hyper-V-Host leer.

## Nächste Schritte
1. Resilient Change Tracking: ab dem zweiten Lauf nur geänderte Blöcke lesen. Dafür den Checkpoint in einen Referenzpunkt umwandeln statt ihn zu löschen, und `QueryChangesVirtualDisk` nutzen.
2. Proxmox-Ziel auf echtem Host testen. Danach optional: VirtIO-Treiber in Windows-Gäste einspielen (dann SCSI/virtio statt SATA/e1000), Prüfung des freien Platzes im Thin-Pool vor dem Schreiben.
3. vTPM-Schlüssel (`.vmgs`) sichern. Bisher gibt es dafür nur eine Warnung.
4. Danach die Migration VMware → Hyper-V: optional vCenter-Anbindung über `govmomi`, Nacharbeiten im Gast (VMware Tools entfernen, Treiber, IP übernehmen).

## Hinweise
- `govulncheck` in der CI schlägt bei neuen Go-Sicherheitsmeldungen an. Abhilfe: Go-Version in `go.mod` und betroffene Module anheben.
- Für schnelle Tests auf einem echten Host hat sich ein kleines Prüfprogramm bewährt: `hyperv.New()` → `List` → `Checkpoint` → `Open` → `Release`, mit SHA-256 der gelesenen Disk. Es ist nicht im Repo.
- Gastbefehle über `qm guest exec` brechen nach 120 s ab. Lange Vorgänge im Gast, etwa die Installation der Hyper-V-Rolle, deshalb losgelöst starten und das Ergebnis in eine Datei schreiben.
- Losgelöst heißt im Gast: als geplante Aufgabe unter SYSTEM. Mit `Start-Process` gestartete Prozesse werden beendet, sobald der Gastbefehl endet.
- PowerShell 5.1: `Invoke-RestMethod` gibt ein JSON-Array als *ein* Objekt zurück. Zum Durchlaufen `foreach ($x in (Invoke-RestMethod …))` nehmen, nicht `@(…)[0]`.
