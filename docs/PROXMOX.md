# Proxmox VE: VMs sichern und wiederherstellen

Der Linux-Agent erkennt einen Proxmox-VE-Host (`/usr/sbin/qm` und `/etc/pve`) und
arbeitet dann als Hypervisor-Agent – wie der Hyper-V-Agent unter Windows:

- **Inventur:** `qm list` + `qm config`. Vorlagen werden ausgelassen. Die VM-ID im
  Backup ist die SMBIOS-UUID (bleibt bei Umbenennen und Migration gleich).
- **Sichern** (im Auftrag oder „Backup starten“):
  - *Laufende VM:* Proxmox-Snapshot ohne RAM (`bastion<zeit>`). Ist der
    QEMU-Gast-Agent aktiviert und erreichbar, friert Proxmox die Dateisysteme im
    Gast ein (Windows: VSS) → **anwendungskonsistent**, sonst absturzkonsistent.
    Gelesen wird aus dem Speicher-Snapshot: LVM-Thin (`snap_<lv>_<snap>`),
    ZFS (`snapdev=visible` für die Dauer des Lesens) oder Ceph (`rbd map`, nur
    lesend).
  - *Ausgeschaltete VM:* `qm set --lock backup`, Platten direkt lesen, danach
    `qm unlock`. Funktioniert mit allen Raw-Speichern (LVM, LVM-Thin, ZFS, Ceph/RBD, `.raw`
    auf dir/NFS/CIFS).
  - Nicht unterstützt: laufende VMs auf Speicher ohne Snapshot (z. B. `.raw` auf
    dir), qcow2/vmdk-Platten. Platten mit `backup=0`, CD-Laufwerke,
    EFI- und TPM-Zustand werden nicht gesichert (EFI wird beim Restore neu
    angelegt; vTPM-Schlüssel gehen verloren → BitLocker-Schlüssel bereithalten).
  - Reste eines abgebrochenen Backups (`bastion*`-Snapshots) werden vor dem
    nächsten Backup gelöscht.
- **Wiederherstellen** („Als neue virtuelle Maschine“ auf einem Proxmox-Ziel): Eine VM aus
  Proxmox bekommt ihre Hardware zurück – ostype, Bus und Slot jeder Platte samt
  Optionen (discard, ssd, iothread, …), SCSI-Controller, NIC-Modell und VLAN,
  Ballooning, Gast-Agent-Einstellung, CPU-Modell, BIOS/OVMF mit
  Secure-Boot-Schlüsseln. Alle anderen VMs bekommen das CPU-Modell
  `x86-64-v2-AES` (Vorgabe der Proxmox-Oberfläche): Mit dem `qm`-Standard
  `kvm64` bleiben Windows 11 24H2, Server 2025 und ihr WinPE beim Start hängen.
  Netzwerkkarten bleiben ohne Auswahl getrennt (`link_down=1`). VMs aus Hyper-V
  bekommen wie bisher SATA/e1000 (Windows) bzw. VirtIO (Linux).
- **Arbeitsspeicher-Prüfung:** Bevor eine VM startet, prüft der Agent den freien
  Speicher des Hosts (`MemAvailable` + freier Swap aus `/proc/meminfo`, 1 GiB
  bleibt für den Host). Ein Systemabbild als VM (Start des Rettungssystems) und
  ein Wiederherstellungstest brechen dann vor dem Anlegen der VM ab, mit dem
  höchsten passenden Wert in der Meldung. Eine VM-Wiederherstellung mit „Starten“
  legt die VM trotzdem an und lässt sie aus.
- **Startfehler:** `qm start` meldet nur „QEMU exited with code 1“. Der Agent
  hängt die letzten Zeilen des Proxmox-Tasklogs an (`pvenode task log`), z. B.
  `kvm: cannot set up guest memory 'pc.ram': Cannot allocate memory`.

## Den Proxmox-Host selbst sichern

Das Systemabbild des Hosts enthält das Proxmox-System mit seiner
Konfiguration, auch die der VMs. Voraussetzung ist ein Systemlaufwerk mit ext4,
xfs oder btrfs (auch auf LVM); ein Host auf ZFS geht nicht. **Nicht enthalten**
sind die Platten der VMs auf LVM-Thin, ZFS oder Ceph: Dafür ein VM-Backup einrichten.
Das Protokoll des Backups nennt jeden Speicher, der fehlt.

Nach der Wiederherstellung gibt es den Thin-Pool (`local-lvm`) nicht mehr, das
Wurzeldateisystem belegt den Platz, bis auf ein Sechstel für Snapshots. Die VMs deshalb auf `local` oder
einen neu angelegten Speicher wiederherstellen.

Getestet (22.12.2026, 0.6.0) mit Proxmox VE 9.3 auf ext4/LVM: Das Abbild startet
als VM, alle Dienste laufen, die Dateien sind identisch.

## Getestet (13.12.2026, 0.4.1+hv13.pve1)

Verschachtelter Proxmox VE 9.3.1, Speicher LVM-Thin und dir:

| Fall | Ergebnis |
|---|---|
| Laufende UEFI-VM, 2 Platten auf LVM-Thin, Gast-Agent | anwendungskonsistent, Gast danach `thawed`, Snapshot + LVs entfernt |
| Ausgeschaltete BIOS-VM, `.raw` auf dir | gesperrt gelesen, danach entsperrt |
| Platte mit `backup=0` | ausgelassen, Warnung im Backup |
| Zweites Backup | 8 GiB gelesen, < 1 MiB neu übertragen |
| Restore als neue VM (LVM-Thin bzw. dir) | bootet in ~15 s, Original-Hardware, SHA-256 von 300 MB (Datenplatte) und 100 MB (Systemplatte) stimmen |
