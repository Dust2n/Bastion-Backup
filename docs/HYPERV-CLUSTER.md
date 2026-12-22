# Systemabbild als Hyper-V-Clusterrolle wiederherstellen

> Seit 0.4.1+hv14 geht ein Image auch auf einen einzelnen Hyper-V-Host und auf Proxmox VE, Übersicht in [WIEDERHERSTELLUNG.md](WIEDERHERSTELLUNG.md). Dieses Dokument beschreibt den Clusterfall.

## Vorbereitung

Server, Windows-Agent auf jedem gewünschten Zielknoten und Rettungsmedien aus demselben Stand bauen. Das neue WinPE-ISO startet ohne Tastendruck. Ältere Rettungsmedien erkennen das VM-Ticket nicht. Die vorhandenen Dateinamen im Datenverzeichnis des Servers bleiben erhalten.

- Für Windows wird `rescue/bastion-rescue-winpe.iso` aus dem WinPE-Build benötigt.
- Für Linux wird `rescue/bastion-rescue-linux.iso` aus dem Linux-Build mit ISO benötigt.
- Der Agent benötigt lokal die PowerShell-Module Hyper-V und FailoverClusters sowie Zugriff auf Clusterverwaltung, VHDX und CSV. Die Clusterabfrage läuft beim Inventarabgleich des Agenten.
- Einen isolierten virtuellen Switch mit DHCP und Zugriff auf die beim Host-Agenten hinterlegte Bastion-URL bereitstellen. Auflösung des Servernamens und Zertifikat prüfen. Im Rettungsnetz ist kein Zugriff auf das Originalsystem erforderlich. Die Netzwerkkarte des Rettungssystems hat kein VLAN: An einem Trunk-Switch erreicht sie nur das ungetaggte Netz.
- Für das spätere Gastnetz einen auf allen vorgesehenen Knoten gleich benannten Switch verwenden. Für den ersten Test das Gastnetz getrennt lassen.

## Ablauf am Beispiel

1. Unter **Wiederherstellung** eine Vollsicherung des Systems auswählen. Über **Wiederherstellen → Als neue virtuelle Maschine** den Zielknoten und das Cluster Shared Volume wählen. Bei einem reinen Datei-Backup steht diese Funktion nicht zur Verfügung.
2. Datenträger, RAM und CPU prüfen. Für den ersten Versuch einen eigenen Namen verwenden, zum Beispiel mit der Endung **-restore**, das Rettungsnetz auswählen und den Start deaktiviert lassen.
3. Der Host erstellt die VM unter dem CSV-Mountpunkt in `VMs\<Name>`. Die Platzprüfung rechnet mit den vollständigen virtuellen Platten, dem Start-RAM und 1 GiB Reserve. Gleich große Platten werden in Schritten von 1 MiB vergrößert, damit das Rettungssystem sie bei geänderter Reihenfolge eindeutig erkennt.
4. Im Auftrag den Fortschritt verfolgen. Das Rettungssystem arbeitet mit einem auf das Image begrenzten Ticket. Der Host wartet zunächst bis zu 15 Minuten auf Fortschritt, danach maximal 30 Minuten ohne Änderung. Die gesamte Laufzeit ist auf 48 Stunden begrenzt.
5. Nach Erfolg in der Clusterverwaltung prüfen, dass die Rolle vorhanden und ausgeschaltet ist. Keine Rettungs-DVD, Ticketplatte oder temporäre Netzwerkkarte darf mehr verbunden sein. Anschließend isoliert starten, Anmeldung, Laufwerke, Dateien und Dienste prüfen. Der Auftrag selbst prüft keinen erfolgreichen Betriebssystemstart.
6. Den Klon vor Produktivanschluss eindeutig benennen, IP-Konfiguration und Domänenidentität prüfen und den Bastion-Agenten neu anmelden. Der Restore entfernt die Agentenkonfiguration an den Standardpfaden. Abweichende Installationspfade separat prüfen.
7. Im Testcluster Live-Migration auf einen zweiten Knoten und kontrolliertes Failover testen. Danach erneut Daten und Dienste prüfen.

## Grenzen und Fehlerfälle

- Für ein Image werden ein Systemvolume, zuordenbare Partitionen und BIOS/MBR oder UEFI/GPT benötigt. Der Assistent erzeugt dynamische VHDX und eine neue Netzwerkkarte. Er übernimmt keine physische MAC-Adresse. Secure Boot ist beim Image-Restore deaktiviert. vTPM-Schlüssel werden nicht übertragen. BitLocker-Wiederherstellungsschlüssel bereithalten.
- Windows benötigt vorhandene Hyper-V-Treiber im Image. Linux benötigt ein unterstütztes GRUB- und initramfs-Setup. Fehlende Treiberpakete werden nicht heruntergeladen.
- Für native Hyper-V-Backups kann im vorhandenen VM-Dialog ein CSV gewählt werden. Die Platten werden direkt geschrieben. Einzelhost und Proxmox bleiben für native VM-Backups verfügbar.
- Bei Fehler oder Abbruch versucht der Host, die neu erzeugte Rolle, VM und den exklusiv angelegten Ordner zu entfernen. Nach Hostausfall oder unklarer Zuordnung die Auftragslogs und verbleibende Ressourcen auf dem CSV prüfen. Eine unvollständige VM nicht starten.
- Vor Freigabe zusätzlich unbekanntes CSV, Namenskollision, fehlenden Speicher, unterbrochenes Rettungsnetz und manuellen Abbruch im Testcluster prüfen. In allen Fällen müssen vorhandene VMs und das Original unverändert bleiben.
