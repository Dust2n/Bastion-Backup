# Bastion in Rust

Hier entsteht Bastion neu in Rust. Noch nicht für den Einsatz gedacht, bis zum Ende gilt die Go-Version im übrigen Repository.

| Ordner | Inhalt |
|---|---|
| `core` | Datenmodell, Blockgrenzen, Verschlüsselung, Blockspeicher, Exportdatei |
| `server` | der Server: gleiche Schnittstelle, gleiche Datenbank und gleicher Speicher wie in Go |
| `agent` | der Agent: gleiche Aufträge, gleiche Einstellungen und gleiche Befehle wie in Go |
| `windows` | Aufrufe von Windows für den Agent, der einzige Ort mit `unsafe` |

Die Oberfläche kommt aus `internal/server/web` und `internal/server/webext`.

## Stand

Server und Agent arbeiten in jeder Mischung mit ihren Gegenstücken aus Go. Der Go-Server kann denselben Datenordner öffnen und umgekehrt, nur nicht beide gleichzeitig.

Fertig im Server:

- Agents anbinden, Ordner durchsuchen, Dateien sichern und zurückspielen
- Aufträge mit Zeitplan, Aufbewahrung, Wiederholung und Abbruch
- Prüfen, Bereinigen, beschädigte Blöcke erkennen und ersetzen
- Löschen mit Freigabe durch eine zweite Person, Benutzer, Protokoll
- In Sicherungen blättern und suchen, Dateien und Ordner herunterladen
- Export und Import als verschlüsselte Datei, Sicherungen an einen anderen Speicherort verschieben
- Sicherung des Servers und `bastion-server restore`
- Mail, Anmeldung über Active Directory, eigenes Zertifikat für den Browser
- Agents verteilen über SSH und WinRM, `bastion-server update`, Einrichten als Dienst
- Auslastung, Handbuch, Überwachung von außen, Protokoll als CSV, neu installierte Rechner zusammenführen
- Sicherungen als neue VM (Hyper-V, Proxmox, VMware) oder als ganzes System zurückspielen, mit eigener oder übernommener Identität
- Starttests nach Zeitplan
- Import aus Acronis, VMware-Hosts direkt oder über einen Agent
- Rettungssystem für Windows und Linux im Paket, auch als Netzwerkstart ohne USB-Stick

Fertig im Agent für Linux:

- Dateien und ganze Systeme sichern (LVM- und btrfs-Snapshots), zurückspielen, prüfen, Export als Datei
- Einrichten als Dienst, signierte Updates, Übernahme einer Identität, Start des Rettungssystems
- Proxmox VE: VMs sichern, als neue VM zurückspielen, Systemabbild als VM, Starttest
- VMware: Hosts betreuen, ihre VMs sichern, laufende ohne Kopie über eine Hilfs-VM, und VMs wie Systemabbilder dort anlegen
- Rettungssystem: mit Code, aus einer Exportdatei ohne Netz oder als laufendes System, auch auf kleinere Platten
- Rettungssystem sichert den Rechner ohne Agent: auf Platte, Freigabe oder Server
- Rettungssystem sichert auch Windows, mit BitLocker, und spielt es zurück, mit UEFI und im alten BIOS-Modus

Fertig im Agent für Windows:

- Dateien und ganze Systeme sichern (VSS), zurückspielen, prüfen, Export als Datei
- Einrichten als Dienst, mit einer Aufgabe, die ihn nach einem gescheiterten Start nachstartet
- Hyper-V: VMs sichern, als neue VM zurückspielen, Systemabbild als VM, Starttest
- Import aus Acronis
- Rettungssystem unter WinPE: mit Code, aus einer Exportdatei oder als laufendes System, auch auf kleinere Platten, Sichern wie unter Linux

Fehlt noch:

- Systemabbild als VM direkt auf ein Cluster-Volume (CSV): geschrieben, aber noch nicht bis zum Ende geprüft, die Testumgebung war dafür zu langsam. Auf eine lokale Platte des Hosts ist es geprüft.
- Server unter Windows, damit auch der Windows-Installer und das Bauen von WinPE direkt auf dem Server. Das Paket zum Bauen geht.

## Pakete

`tools/release-rust.sh 0.8.0` baut Debian-Pakete und Archive für amd64. Namen, Ordner und Dienst sind dieselben wie bei Go: `apt install ./bastion-server_0.8.0_amd64.deb` stellt einen vorhandenen Server um. Die Agents aktualisiert man danach wie nach jedem Server-Update. Was der Bau braucht, steht oben im Skript.

## Prüfen

Bei jedem Hochladen prüft und baut `.github/workflows/ci.yml`, einschließlich des Umstiegs vom letzten Release. Den Compiler legt `rust-toolchain.toml` fest.

| Befehl | Prüft |
|---|---|
| `cargo test` | einzelne Bausteine |
| `cargo audit` | bekannte Sicherheitslücken in den Bibliotheken |
| `servertest.py` | Server mit echtem Agent (Go oder Rust): sichern, zurückspielen, Abstürze, beschädigter Block, Wechsel zum Go-Server und zurück |
| `dateitest.py` | blättern, herunterladen, Export und Import mit dem Go-Server als Gegenprobe, verschieben, Server neu aufsetzen |
| `vmtest.py` | VMs, ganze Systeme, Starttests, Import, VMware, Rettungssystem und Netzwerkstart mit gespielten Hosts, dazu jede Antwort im Vergleich zum Go-Server |
| `pvetest.py` | Agent auf einem echten Proxmox-Host: sichern, zurückspielen, Kopie starten, Starttest, Abbruch |
| `rettungstest.py` | Rettungssystem mit echten Starts auf einem Proxmox-Host: ganze VM, mit Code, ohne Netz aus einer Exportdatei, laufendes System, Sichern ohne Agent auf drei Ziele |
| `windowstest.ps1` | auf einem Windows-Rechner: Rechte, Ströme, Verweise, Löcher, lange Namen; Go und Rust lesen gegenseitig ihre Exportdateien |
| `sqltest.ps1` | auf einem Wegwerf-Rechner mit SQL Server: Backups unter Dauerlast, jede Transaktion nach dem Zurückspielen, Warnung bei gestörtem SQL Server |
| `esxtest.py` | VMs eines echten ESXi-Hosts sichern, Platten vergleichen, als neue VM zurückspielen und wieder löschen |
| `quertest.py` | echte Hosts anbinden (ESXi, Proxmox, Hyper-V), VMs und Systemabbilder quer zwischen ihnen zurückspielen |
| `updatetest.py` | fertiges Paket: Server über die Weboberfläche aktualisieren, falsche Pakete ablehnen, bei einem Fehler zurück zur alten Version |
| `../tools/praxistest.py` | fertige Pakete: Go installieren, sichern, auf Rust aktualisieren, zurückspielen, Server neu aufbauen |
| `netztest.py` | Mail, eigenes Zertifikat, Update, auf Wunsch Verteilung an echte Rechner und Active Directory |
| `kreuztest.py` | Go und Rust lesen gegenseitig ihre Exportdateien |
| `kreuztest-speicher.sh` | Go und Rust arbeiten abwechselnd im selben Blockspeicher |
| `lasttest.py` | Antwortzeiten und Speicher des Servers mit vielen gespielten Geräten, einem halben Jahr Verlauf und allen Backups auf einmal |
| `dauertest.py` | stundenlang sichern, zurückspielen, prüfen und aufräumen, mit harten Abstürzen |
| `nastest.py` | NAS fällt mitten im Betrieb aus und kommt wieder |
| `iscsitest.py` | iSCSI-Laufwerke als Speicherziel |
| `pxetest.py` | Rechner über das Netz ins Rettungssystem starten (UEFI, Secure Boot, altes BIOS), sichern und zurückspielen |
| `ladetest.py` | misst das Hochladen über ein Netz mit 1 Gbit/s, viele kleine und wenige große Dateien |
| `pausetest.py` | Anhalten und Bandbreite laufender Aufträge |
| `freigabetest.py` | SMB- und NFS-Freigaben, die der Server selbst einhängt |
| `plattentest.py` | Festplatten einrichten, RAID mit Ausfall und Ersatz. Löscht die Testplatten |
| `messen.py` | Zeit, Rechenzeit und Arbeitsspeicher von beiden |

In `vergleich` liegen die Gegenstücke in Go.

## Messung des Probestücks (22.12.2026)

Kreuztest: 3078 Einträge mit allen Dateiarten von Linux, in allen vier Richtungen keine Abweichung. Beschädigte und abgeschnittene Dateien werden abgelehnt.

Gemessen auf 8 Kernen (Xeon E5-2690 v4), Quelle und Ziel im Arbeitsspeicher, mittlerer Wert (Median) aus drei Läufen. Beide Programme haben den gleichen Aufbau und gleich viele Threads.

| | Zeit Go | Zeit Rust | CPU Go | CPU Rust | RAM Go | RAM Rust |
|---|---|---|---|---|---|---|
| `/usr/lib` (1,5 GB) sichern | 3,9 s | 2,6 s | 19,6 s | 15,9 s | 409 MB | 164 MB |
| `/usr/lib` zurückspielen | 2,5 s | 1,2 s | 11,8 s | 3,9 s | 139 MB | 96 MB |
| zwei große Dateien (2,4 GB) sichern | 6,2 s | 5,3 s | 31,6 s | 25,6 s | 360 MB | 67 MB |
| zwei große Dateien zurückspielen | 2,7 s | 1,4 s | 17,0 s | 4,9 s | 152 MB | 116 MB |

Zur Einordnung:

- Go schafft schon rund 390 MB/s beim Sichern. Ein Netz mit 1 Gbit/s überträgt höchstens etwa 120 MB/s.
- Ein Teil des Unterschieds ist der Aufbau, nicht die Sprache: Der Go-Agent spricht auch bei einer Datei über seine Server-Schnittstelle und sammelt bis zu 32 MB für eine Anfrage.
- 64 MB braucht in beiden Sprachen allein die Schlüsselableitung aus dem Passwort.
- Das Blockverzeichnis des Servers wird durch Rust nicht kleiner: 5 Millionen Blöcke belegen in Go heute 576 MB, in Go mit kürzeren Einträgen 384 MB, in Rust mit denselben kürzeren Einträgen 371 MB.
