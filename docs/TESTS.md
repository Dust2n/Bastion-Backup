# Testnachweis

Was nachweislich funktioniert, womit es geprüft wurde und was noch offen ist.

**Neuer Eintrag:** Datum, Version, was geprüft wurde und das Ergebnis, auch wenn es gescheitert ist. Keine echten Rechnernamen, Adressen oder Zugangsdaten.

| Zeichen | Bedeutung |
|---|---|
| ✅ | bestanden |
| ❌ | gescheitert, Grund steht dabei |
| ⏳ | begonnen, Ergebnis fehlt noch |

## Automatisch bei jeder Änderung

[Alle Läufe mit Protokoll](https://github.com/Dust2n/Bastion-Backup/actions/workflows/ci.yml). Eine Version erscheint nur, wenn alle Prüfungen bestanden sind. Der Praxistest installiert dabei die fertigen Pakete, sichert, aktualisiert, spielt zurück, baut den Server neu auf und vergleicht jede Datei. Was die einzelnen Testprogramme prüfen, steht unter [Prüfen](../rust/README.md#prüfen).

## Echte Hardware

| Datum | Version | Rechner | Geprüft | Ergebnis |
|---|---|---|---|---|
| 24.12.2026 | 0.8.0+rc2 (Vorstand) | Büro-PC, Windows 11 Pro 25H2, NVMe (AHCI), 53,7 GiB belegt | Windows-Rettungs-ISO über Ventoy gestartet, Netzwerk und Server erreichbar | ✅ |
| 24.12.2026 | 0.8.0+rc2 (Vorstand) | derselbe | Installiertes Windows finden | ❌ Die Windows-Partition hatte keinen Laufwerksbuchstaben. Behoben, danach ✅ |
| 24.12.2026 | 0.8.0+rc2 (Vorstand) | derselbe | USB-NVMe (954 GiB) im Rettungssystem formatiert und den PC darauf gesichert, anfangs rund 250 MiB/s | ✅ |
| 24.12.2026 | 0.8.0+rc1 (Server) | derselbe | Die Datei im Browser am Server importiert, 40,7 GiB | ✅ im zweiten Anlauf. Beim ersten brach die Übertragung nach 5 % ab, Ursache nicht geklärt |
| 24.12.2026 | 0.8.0+rc2 | zweiter Büro-PC, gleiches Modell, anderes Gerät | Diese Sicherung vom Server zurückgespielt, 40,7 GiB in 8:18 Minuten | ✅ |
| 24.12.2026 | 0.8.0+rc2 | derselbe zweite PC | Zurückgespieltes Windows startet, Anmeldung klappt, Geräte-Manager ohne Warnungen | ✅ |

## Rettungssystem in VMs

| Datum | Version | Geprüft | Ergebnis |
|---|---|---|---|
| 24.12.2026 | 0.8.0+rc2 | Linux, `rettungstest.py` vollständig (12 Minuten). Darin: sichern auf eine dabei formatierte Platte, auf eine Freigabe ohne Passwort und auf den Server; alle drei Sicherungen zurückgespielt und gestartet; Inhalt gleich; gesicherte Platten unverändert | ✅ |
| 24.12.2026 | 0.8.0+rc2 | Linux: Platte zum Formatieren auswählen | ❌ Auch die Systemplatte stand zur Wahl. Vor der Veröffentlichung behoben, der Test prüft es seitdem |
| 24.12.2026 | 0.8.0+rc2 | Windows Server 2025 auf NVMe ohne Laufwerksbuchstaben: USB-Platte formatiert, ohne Passwort gesichert (25,9 GiB in knapp 2 Minuten), Datei geprüft | ✅ |
| 24.12.2026 | 0.8.0+rc2 (Vorstand) | Dasselbe mit Passwort, danach „Datei prüfen“ | ✅ |
| 23.12.2026 | 0.8.0+rc2 (Vorstand) | Windows mit zwei Platten gesichert, auf zwei leere Platten zurückgespielt, danach hart ausgeschaltet: startet, Laufwerksbuchstaben und Prüfsummen gleich | ✅ |

## Server und Agent

| Datum | Version | Geprüft | Ergebnis |
|---|---|---|---|
| 24.12.2026 | 0.8.0+rc2 | `servertest.py`: Abstürze von Server und Agent mitten in der Sicherung, beschädigter Block, Löschen mit Freigabe, Wechsel zum Go-Server und zurück | ✅ |
| 24.12.2026 | 0.8.0+rc2 | `dateitest.py`: blättern, herunterladen, Export und Import, verschieben, Server neu aufsetzen | ✅ |

## Frühere Versionen

Hier stehen die Ergebnisse im Einzelnen:

- [Quelle und Ziel bei VMs und Systemabbildern](WIEDERHERSTELLUNG.md#getestet-13122026-041hv14vm4) (Hyper-V, Cluster, Proxmox VE)
- [Proxmox VE](PROXMOX.md#getestet-13122026-041hv13pve1)
- [VMware ESXi](VMWARE.md)
- [0.6.0](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.6.0): SQL Server, Hyper-V-Cluster, PXE, Import aus Acronis, Störungen
- [0.7.0](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.7.0): Exportdateien ohne Netz, Active Directory, Explorer
- [0.8.0+rc1](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.8.0%2Brc1): Umstieg auf Rust

## Noch nicht geprüft

- Aus dem Rettungssystem auf eine NFS-Freigabe sichern
- BitLocker auf echter Hardware
- Linux-Rettungssystem auf echter Hardware
- Rückweg einer Exportdatei von Band
- Pakete für ARM64 im Betrieb
- Systemabbild als VM direkt auf ein [Cluster-Volume](../rust/README.md#stand)
- Dauerbetrieb über mehrere Wochen
