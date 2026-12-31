# VMs und Systemabbilder auf Hyper-V, Hyper-V-Cluster (S2D), Proxmox und ESXi wiederherstellen

„Wiederherstellen → Als neue virtuelle Maschine“ funktioniert für jede Kombination aus Quelle und
Ziel. Das Ziel ist ein Hyper-V- oder Proxmox-Host mit Bastion-Agent oder ein
[ESXi-Host](VMWARE.md).

| Quelle ↓ / Ziel → | Hyper-V-Host | Hyper-V-Cluster (CSV, z. B. S2D) | Proxmox VE | VMware ESXi |
|---|---|---|---|---|
| VM aus Hyper-V-Backup | Platten 1:1 | Platten 1:1 + Clusterrolle | Platten 1:1, Hardware angepasst | Platten 1:1, Hardware angepasst |
| VM aus Proxmox-Backup | Platten 1:1, Hardware angepasst | Platten 1:1 + Clusterrolle | Platten 1:1, Original-Hardware | Platten 1:1, Hardware angepasst |
| VM aus ESXi-Backup | Platten 1:1, Hardware angepasst | Platten 1:1 + Clusterrolle | Platten 1:1, Hardware angepasst | Platten 1:1, eigene Controller und Netzwerkkarten |
| Systemabbild (Windows/Linux) | Rettungssystem in der VM | Rettungssystem in der VM + Clusterrolle | Rettungssystem in der VM | Rettungssystem in der VM |

Auf einen **echten Rechner** geht jedes dieser Backups mit dem
[Rettungssystem](../wiki.md#9-rettungssystem-winpe--linux--pxe), auch die einer VM.

## VM-Backups

Der Agent des Zielhosts (bei ESXi der Server) schreibt die Platten direkt aus dem Backup (VHDX auf
Hyper-V, Raw-Volume auf Proxmox) und legt die VM an:

- **Hyper-V-Ziel:** Generation aus der Firmware (UEFI → 2, BIOS → 1). Eine
  Generation-1-VM startet auf Hyper-V nur von IDE: Kommt die VM aus Proxmox
  (VirtIO, SCSI oder SATA), liegt die Bootplatte auf IDE 0:0, die übrigen auf
  SCSI. Dateinamen der VHDX kommen vom Volume (`local-lvm:vm-100-disk-1` →
  `vm-100-disk-1.vhdx`). Auf einem CSV wird die VM als Clusterrolle registriert.
- **Proxmox-Ziel:** Eine VM aus Proxmox bekommt ihre Original-Hardware zurück
  (siehe [PROXMOX.md](PROXMOX.md)). Eine VM aus Hyper-V bekommt je nach
  Gastsystem SATA + e1000 (Windows, ihm fehlen die VirtIO-Treiber) oder VirtIO
  (Linux). Das Gastsystem wird geraten; im Dialog lässt es sich festlegen. Eine
  Linux-VM der Generation 2 ohne Secure Boot sieht für Bastion aus wie Windows,
  bootet aber auch mit SATA/e1000; für VirtIO „Linux“ wählen.
- **ESXi-Ziel:** Eine fremde VM und ein Systemabbild bekommen SATA und als
  Netzwerkkarte e1000e (Windows) oder VMXNET3 (Linux), dafür sind die Treiber
  dabei. Einen virtuellen TPM kann ein einzelner Host nicht
  anlegen; die VM entsteht dann ohne, im Protokoll steht ein Hinweis.
  Bei Windows liegt die CD mit den VMware Tools im Laufwerk, installiert werden sie
  von Hand. Maus und Tastatur gehen in der Webkonsole auch vorher.
- Der Gast selbst wird nicht verändert. Linux-Gäste brauchen die Treiber des
  Ziels im initramfs (Debian/Ubuntu-Standardkernel: ja). Windows bringt die
  Hyper-V- und AHCI-Treiber mit (getestet: Server 2025 aus Hyper-V Gen2 startet
  auf Proxmox mit SATA ohne Eingriff). Ältere Windows-Versionen können auf SATA
  mit INACCESSIBLE_BOOT_DEVICE stoppen; dann den Weg über ein Systemabbild
  nehmen, dort aktiviert das Rettungssystem storahci.

## Systemabbilder

Ein Image wird nicht vom Host geschrieben, sondern vom Bastion-Rettungssystem in
der neuen VM. Es partitioniert die leeren Platten, schreibt die Dateisysteme und
macht das System startfähig:

1. Der Agent legt die VM mit leeren Platten an (Image-Platten, auf 4 MiB
   aufgerundet) und lädt das Linux-Rettungssystem, auch für Windows.
2. Eine kleine FAT32-Ticketplatte (auf ESXi eine zweite CD) enthält `bastion-vm.json` – nur für diesen
   Auftrag und dieses Image gültig.
3. Die VM startet von der Rettungs-CD in einem **temporären
   Wiederherstellungsnetz** (Hyper-V-Switch, Proxmox-Bridge oder ESXi-Portgruppe mit DHCP und
   Zugriff auf den Bastion-Server).
4. Das Rettungssystem bereitet die Treiber des Ziels vor: Hyper-V (vmbus,
   storvsc, netvsc) bzw. Proxmox und ESXi (Windows: storahci als Starttreiber;
   Linux: virtio, ahci). Es meldet Fortschritt und Ergebnis über den Server und schaltet
   die VM aus.
5. Der Agent entfernt CD, Ticketplatte und Netzwerkkarte, setzt die Bootreihenfolge
   und hängt die VM an das gewählte Netzwerk (sonst getrennt). Auf einem CSV
   registriert er die Clusterrolle.

Ziel-spezifisch:

- **Hyper-V-Host / Cluster:** Die Rettungs-ISO liegt im VM-Ordner. Secure Boot
  ist für die Image-VM aus.
- **Proxmox:** Die Rettungs-ISO kommt auf den ersten aktiven ISO-Speicher
  (`<speicher>:iso/bastion-rescue-vm<id>.iso`) und wird danach gelöscht; ohne
  ISO-Speicher bietet der Host keinen Image-Restore an. Windows bekommt SATA und
  e1000, Linux VirtIO-SCSI und VirtIO-Netz. Windows-Images mit UEFI starten mit
  Secure Boot (Microsoft-Schlüssel), Linux ohne. CPU-Modell `x86-64-v2-AES`.
- **ESXi:** Rettungs-ISO und Ticket liegen im Ordner der VM und werden danach
  gelöscht. Das VLAN steckt in der Portgruppe. Das Rettungsmedium muss
  mindestens so neu sein wie der Server.
- Schaltet sich die VM aus, ohne dass das Rettungssystem ein Ergebnis gemeldet
  hat (z. B. vom Host wegen Speichermangels beendet), bricht der Auftrag nach
  etwa 40 Sekunden mit einem Hinweis ab und räumt die VM wieder ab.

Linux: Die Partitionen werden neu angelegt und bekommen neue GPT-GUIDs.
`/etc/fstab`-Einträge mit `PARTUUID=` oder `PARTLABEL=` für wiederhergestellte
Dateisysteme schreibt das Rettungssystem auf `UUID=` um (Dateisystem-UUIDs
bleiben erhalten). Das gilt auch für Images auf echter Hardware.

Nicht im Image enthaltene Datenplatten (z. B. eigene Datenplatten einer Linux-VM)
fehlen der neuen VM; fstab-Einträge dafür sollten `nofail` haben.

## Getestet (13.12.2026, 0.4.1+hv14.vm4)

Labor auf pve04: einzelner Hyper-V-Host HV01 (Server 2025), Cluster S2DCL mit
zwei Knoten, S2D und CSV, verschachtelter Proxmox VE 9.3.1. Quellen:
Linux-Image von `deb-run` (Debian 13, UEFI, PARTUUID in fstab), Windows-Image von
BASTION-W01 (Server 2025, UEFI, 14,7 GiB), Hyper-V-VMs GUEST01 (Windows, Gen2)
und `img-deb-hv` (Debian, Gen2), Proxmox-VMs `deb-run` (UEFI, 2 Platten) und
`deb-off` (SeaBIOS, VirtIO).

| Quelle → Ziel | Ergebnis |
|---|---|
| Linux-Image → Hyper-V-Host | bootet, Hyper-V-Treiber geladen, fstab auf UUID |
| Linux-Image → S2D-Cluster | Clusterrolle online, Heartbeat OK |
| Linux-Image → Proxmox | bootet mit VirtIO-SCSI/-Netz, `/` und `/boot/efi` eingehängt |
| Windows-Image → Hyper-V-Host | Server 2025 bis Anmeldebildschirm, KVP meldet das OS (14,7 GiB in 17 min) |
| Windows-Image → S2D-Cluster | Rolle online, Live-Migration (Test vom 13.12., hv12.s2d1) |
| Windows-Image → Proxmox | WinPE auf QEMU, SATA + Secure Boot, bis Anmeldebildschirm (11 min) |
| Proxmox-VM (UEFI) → Hyper-V-Host | Gen2, 2 Platten, bootet bis Login |
| Proxmox-VM (BIOS) → Hyper-V-Host | Gen1, Bootplatte auf IDE 0:0, Heartbeat OK |
| Proxmox-VM → S2D-Cluster | Rolle online, Live-Migration 6 s |
| Proxmox-VM → Proxmox | Original-Hardware (Test hv13.pve1) |
| Hyper-V-VM (Linux) → Proxmox | VirtIO, bootet (Gastsystem „Linux“ gewählt) |
| Hyper-V-VM (Windows) → Proxmox | SATA + e1000, bis Anmeldebildschirm |
| Hyper-V-VM → S2D-Cluster | Rolle online, Heartbeat OK |
| Hyper-V-VM → Hyper-V-Host | früherer Test |
| VM während Image-Restore hart ausgeschaltet | Auftrag bricht nach 30 s mit Hinweis ab, VM entfernt |

Dabei gefundene und behobene Fehler:

- Linux-Image: neue PARTUUIDs → systemd im Notfallmodus (betraf auch echte Hardware), jetzt fstab-Umschreibung.
- VHDX-Name aus Proxmox-Volume (`nest-thin:vm-100-disk-1`) enthielt `:`.
- Proxmox-VMs mit `kvm64`: WinPE/Server 2025 hingen beim Start.
- Image-Platten werden auf 4 MiB aufgerundet (LVM rundet auf Extents, das Rettungssystem sucht die exakte Größe).
