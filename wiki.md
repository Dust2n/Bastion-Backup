# Bastion Backup – Wiki

Handbuch für Betrieb, Administration und Notfall. In der Weboberfläche steht unter **Handbuch** immer die Fassung zur installierten Version.

**Inhalt**

[Im Notfall](#im-notfall)

1. [Überblick](#1-überblick)
2. [Architektur](#2-architektur)
3. [Installation des Servers](#3-installation-des-servers)
4. [Agents verteilen](#4-agents-verteilen)
5. [Speicherziele](#5-speicherziele)
6. [Backup-Aufträge](#6-backup-aufträge)
7. [Wie ein Backup abläuft](#7-wie-ein-backup-abläuft)
8. [Wiederherstellung](#8-wiederherstellung)
9. [Rettungssystem (WinPE / Linux / PXE)](#9-rettungssystem-winpe--linux--pxe)
10. [Restore-Prüfung](#10-restore-prüfung)
11. [Server-Backup und Notfall-Wiederherstellung des Servers](#11-server-backup-und-notfall-wiederherstellung-des-servers)
12. [Weboberfläche](#12-weboberfläche)
13. [Einstellungen (Referenz)](#13-einstellungen-referenz)
14. [Kommandozeile (Referenz)](#14-kommandozeile-referenz)
15. [Netzwerk und Firewall](#15-netzwerk-und-firewall)
16. [Sicherheit](#16-sicherheit)
17. [Wartung und Updates](#17-wartung-und-updates)
18. [Fehlerbehebung](#18-fehlerbehebung)
19. [Grenzen](#19-grenzen)
20. [Überwachung von außen](#20-überwachung-von-außen)

---

## Im Notfall

| Was ist passiert? | Was tun? |
|---|---|
| Eine Datei oder ein Ordner fehlt | [Dateien und Ordner](#dateien-und-ordner) zurückholen |
| Ein Rechner ist defekt oder startet nicht mehr | [Rettungssystem](#bedienung) starten und das [ganze System](#ganzes-system) wiederherstellen |
| Eine VM ist verloren | Als [neue virtuelle Maschine](#virtuelle-maschine) wiederherstellen |
| Der Rechner erreicht den Bastion-Server nicht | Mit einer [Exportdatei](#exportdatei-backup-ohne-verbindung-zum-server) wiederherstellen |
| Der Bastion-Server selbst ist verloren | [Server neu aufbauen](#notfall-server-neu-aufbauen). Dafür braucht es das Server-Backup und sein Passwort |

Läuft der Server nicht mehr, ist auch das Handbuch in der Weboberfläche weg. Deshalb rechtzeitig drucken oder als PDF ablegen (**Handbuch → Drucken**), zusammen mit der Serveradresse und einem Hinweis, wo die Passwörter liegen.

---

## 1. Überblick

Bastion ist eine selbst gehostete, zentral verwaltete Backup-Lösung für Windows- und Linux-Rechner.

| Funktion | Kurz |
|---|---|
| Zentrale Verwaltung | Weboberfläche für Systeme, Backup-Aufträge, Speicherziele, Wiederherstellung und Verteilung |
| Agent | ein Programm (~10 MB), Windows-Dienst bzw. systemd-Dienst, erscheint unter „Installierte Apps“ |
| Backups im laufenden Betrieb | Windows: VSS **mit Writern** (anwendungskonsistent), Linux: LVM/btrfs |
| Image-Backups | bootfähig, Wiederherstellung auch auf **kleinere** oder größere Festplatten |
| Image-Restore per Klick | Rechner startet selbst in WinPE/Linux im RAM, spielt das Image ein, startet neu |
| Datei-Restore | an den Originalort, anderswohin, oder Download im Browser |
| Systeme anbinden | mit Adresse, Benutzer und Passwort über WinRM oder SSH, mit Vorab-Prüfung; per Befehl oder Gruppenrichtlinie; ESXi ohne Agent |
| Speicher | Deduplizierung, zstd, AES-256-GCM, mehrere Speicherziele, auch eingehängte Freigaben |
| Restore-Prüfung | liest Backups vollständig und prüft Startfähigkeit, auch automatisch |
| Server-Backup | Datenbank + Schlüssel verschlüsselt in jedes Speicherziel, Wiederherstellung per Befehl |

---

## 2. Architektur

```
 Rechner (Agent) ──HTTPS, Zertifikat gepinnt──► Bastion-Server ──► Speicherziel(e)
   Windows: VSS, NTFS direkt gelesen             Weboberfläche, API      Chunks (dedupliziert,
   Linux:   LVM/btrfs-Snapshot                   Zeitplanung, Rollout    komprimiert, verschlüsselt)
                                                 SQLite-Datenbank        snapshots/*.json
                                                 PXE (optional)          server-backup/*.bsb
```

- **Verbindungsrichtung:** Die Agents bauen die Verbindung selbst auf (Long-Polling auf `/api/agent/poll`). Am Client muss **kein Port** geöffnet werden.
- **Datenformat:**
  - Dateien werden mit FastCDC in inhaltsabhängige Blöcke (Chunks) zerlegt.
  - Ein Chunk wird über seinen SHA-256 identifiziert, mit zstd komprimiert und mit AES-256-GCM verschlüsselt.
  - Gleiche Blöcke speichert ein Speicherziel nur einmal, auch über alle Rechner hinweg.
- **Verzeichnisbaum:** Jedes Volume wird als JSONL-Baum mit allen Metadaten gespeichert, selbst wieder in Chunks.
- **Snapshot-Beschreibung:** Ein Backup ist eine JSON-Beschreibung (Rechner, Zeit, Partitionslayout, Volumes, Baum-Chunks). Sie liegt in der Datenbank **und** als Datei im Speicherziel (`snapshots/<id>.json`).

### Warum dateibasierte Images?
Ein Sektor-Image passt nicht auf eine kleinere Festplatte. Bastion sichert deshalb jedes Volume aus dem Snapshot mit allen Metadaten, dazu das Partitionslayout:
- Windows: ACLs, alternative Datenströme, Reparse-Points, Hardlinks, 8.3-Namen, Attribute, Zeitstempel
- Linux: Besitzer, Rechte, xattrs, ACLs, Gerätedateien, Hardlinks

Beim Restore wird die Zielplatte neu partitioniert (auf die neue Größe skaliert), die Dateien werden eingespielt und das System wird bootfähig gemacht:
- Windows: `bcdboot`, Laufwerksbuchstaben in `MountedDevices`
- Linux: `grub-install`, initramfs, gleiche UUIDs

### Datenverzeichnis des Servers

| Pfad | Inhalt |
|---|---|
| `bastion.db` | SQLite-Datenbank (Systeme, Aufträge, Vorgänge, Backups, Benutzer, Einstellungen) |
| `keys\repo.key` | **Schlüssel aller Backups** |
| `keys\signing.key` | Signaturschlüssel für Agent-Updates |
| `keys\vault.key` | Schlüssel für gespeicherte Zugangsdaten |
| `tls\cert.pem`, `tls\key.pem` | Server-Zertifikat (Agents pinnen den Fingerabdruck) |
| `repo\` | Standard-Speicherziel |
| `agents\<os>-<arch>\` | Agent-Programme für Verteilung und Updates |
| `rescue\` | `winpe.wim`, `winpe-bcd`, `winpe-boot.sdi`, ISO, Linux-Kernel/initrd |
| `snapshots\`, `cache\` | Kopien der Backup-Beschreibungen, Index für den Backup-Browser |
| `server.log` | Server-Protokoll |
| `initial-admin-password.txt` | Startpasswort des Benutzers `admin` |

---

## 3. Installation des Servers

### Einrichten
Der Server läuft unter Linux auf AMD64, ab glibc 2.28 (zum Beispiel Debian 10 oder Ubuntu 20.04).

```bash
sudo ./bastion-server -install-service -data /var/lib/bastion-server -listen :8443
```

**Debian/Ubuntu:** Paket `bastion-server_<Version>_amd64.deb` aus dem Release:
```bash
sudo apt install ./bastion-server_<Version>_amd64.deb
```

| Pfad | Inhalt |
|---|---|
| `/opt/bastion-server/` | Server-Programm, Rettungsskripte, Dokumentation, Agent-Programme (Quelle) |
| `/usr/bin/bastion-server` | Verweis auf das Programm |
| `/etc/default/bastion-server` | `BASTION_DATA` (Datenverzeichnis) und `BASTION_OPTS` (`-listen :8443`, `-pxe`, `-http …`); bleibt bei Updates erhalten |
| `/usr/lib/systemd/system/bastion-server.service` | Dienst `bastion-server`, startet automatisch |
| `/var/lib/bastion-server/` | Datenverzeichnis (Standard), Rechte 700, root |

- Bei der Installation werden die Agents nach `<data>/agents` kopiert, der Dienst gestartet und die Zugangsdaten für die erste Anmeldung angezeigt.
- Nach einer Änderung in `/etc/default/bastion-server`: `sudo systemctl restart bastion-server`. Beim Wechsel des Datenverzeichnisses den alten Inhalt mitnehmen.
- War der Server vorher mit `-install-service` eingerichtet, hat `/etc/systemd/system/bastion-server.service` Vorrang; die Installation weist darauf hin, wie man auf die Paket-Unit umstellt.
- `sudo apt remove bastion-server` beendet den Dienst; das Datenverzeichnis bleibt auch bei `purge` erhalten.

Danach:
1. Weboberfläche öffnen: `https://<server>:8443`. Benutzer `admin`, Passwort aus `initial-admin-password.txt`, danach ändern.
2. **Verwaltung → Allgemein → Adresse für Agenten** eintragen (z. B. `https://backup01.firma.local:8443`).
3. **Verwaltung → Updates und Wartung → Server-Backup:** Passphrase festlegen (siehe [Kapitel 11](#11-server-backup-und-notfall-wiederherstellung-des-servers)). **Nicht überspringen.**
4. Unter **Speicher** Speicherziele anlegen, mindestens eines auf einem anderen Gerät (NAS).
5. Rettungssystem herunterladen ([Kapitel 9](#9-rettungssystem-winpe--linux--pxe)).
6. [Agents verteilen](#4-agents-verteilen) und [Aufträge anlegen](#6-backup-aufträge).

**Domänenzertifikat für die Weboberfläche**

1. Einen eigenen DNS-Namen wie `backup.firma.local` auf die Server-IP zeigen lassen. Für Agents und Rettungsmedien die bisherige Adresse beibehalten.
2. Ein Zertifikat für Serverauthentifizierung mit diesem DNS-Namen im SAN ausstellen lassen. Als PFX oder P12 mit privatem Schlüssel und Zwischenzertifikaten exportieren. Die Clients müssen der ausstellenden CA vertrauen.
3. Über eine geprüfte HTTPS-Verbindung am Bastion-Server als Administrator anmelden. Unter **Verwaltung → Zertifikate** den Namen ohne Port eingeben, Datei auswählen (maximal 1 MB) und Passwort eingeben. **Zertifikat prüfen** zeigt die Vorschau. Nach **Zertifikat übernehmen** gilt es für neue Verbindungen zu diesem Namen, etwa `https://backup.firma.local:8443`.
4. Das Webzertifikat lässt sich dort ersetzen und entfernen. Bastion speichert den privaten Schlüssel verschlüsselt in der Datenbank. Das Importpasswort wird verworfen. Bei TLS-Terminierung an einem Reverse Proxy verwaltet der Proxy das sichtbare Zertifikat.

Das Standardzertifikat in `tls/cert.pem` und `tls/key.pem` bleibt für die IP und andere Namen aktiv. Bereits verteilte Agents prüfen dessen Fingerabdruck.

**Reverse-Proxy:** zusätzlich `-http 127.0.0.1:8080` starten und den Proxy darauf zeigen lassen.

---

## 4. Agents verteilen

Systeme bindet ein Administrator unter **Systeme → System hinzufügen** an.

### Ein System hinzufügen

1. **Systeme → System hinzufügen** öffnen und Windows, Linux, Proxmox, Hyper-V oder VMware ESXi wählen.
2. Adresse, Benutzer und Passwort eingeben und **Verbinden**. Mehrere Rechner mit denselben Zugangsdaten mit Komma trennen. Bei einem Hyper-V-Cluster genügt sein Name: Bastion bindet alle Hosts darin an, die es noch nicht kennt. Bei Proxmox alle Hosts angeben.
3. Den Rest macht der Server: Er prüft Anmeldung, Rechte und den Rückweg zum Server, installiert den Agent und wartet, bis er sich meldet. Passt etwas nicht, ändert er auf keinem der Rechner etwas und nennt den Grund. Das Passwort wird nicht gespeichert.

Auf [VMware ESXi](docs/VMWARE.md) wird nichts installiert, der Server verbindet sich selbst.

| Methode | Voraussetzung |
|---|---|
| WinRM (Windows, Hyper-V) | HTTPS (5986) mit einem Zertifikat, dem der Server vertraut. Sonst fragt Bastion nach, ob es auch über HTTP gehen soll (`winrm quickconfig`, 5985): Der Rechner lässt sich dann nicht prüfen und könnte die Anmeldung weiterreichen, deshalb kein Domänen-Admin-Konto verwenden |
| SSH (Linux, Proxmox) | Anmeldung mit Passwort, root oder ein Konto mit sudo |

**Remote-UAC:** Lokale Administratorkonten (außer dem eingebauten „Administrator“) haben über das Netz keine Adminrechte. Abhilfe: Domänenkonto verwenden oder auf dem Client einmalig:
```
reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System /v LocalAccountTokenFilterPolicy /t REG_DWORD /d 1 /f
```

### Mehrere Systeme auf einmal

**Verwaltung → Agent-Verteilung** installiert auf vielen Systemen mit gespeicherten Zugangsdaten. Hat ein Windows-Rechner kein Zertifikat, dem der Server vertraut, gibt es zwei Wege:

- **Zertifikat der Rechner ignorieren** vor der Installation ankreuzen, oder im Verlauf beim fehlgeschlagenen Eintrag auf **Zertifikat ignorieren** klicken. Der Server prüft dann nicht, ob er wirklich mit dem richtigen Rechner spricht. Dafür kein Domänen-Admin-Konto verwenden.
- WinRM auf dem Rechner über HTTPS (5986) mit einem vertrauenswürdigen Zertifikat einrichten.

### Mit Befehl installieren

Für Rechner, auf die der Server nicht zugreifen kann oder soll:

1. Im selben Fenster **Mit Befehl installieren** wählen, Gültigkeit und Zahl der Installationen festlegen, **Befehl erzeugen** und **Befehl kopieren**. Blockiert der Browser die Zwischenablage, den Befehl markieren und mit Strg+C kopieren.
2. Den Befehl auf dem Zielsystem ausführen: unter Windows in PowerShell **als Administrator**, unter Linux im Terminal. Bei einem Cluster auf jedem Host.
3. Das System erscheint kurz darauf unter **Systeme**.

Das Zielsystem muss die Adresse im Befehl erreichen. Unter Windows verwendet der Befehl `curl.exe` mit `--pinnedpubkey`, prüft zusätzlich die SHA-256-Prüfsumme und installiert den Agent als Dienst. Der Befehl enthält einen vertraulichen Installationscode und lässt sich nach dem Schließen nicht erneut anzeigen.

Ist auf dem System schon ein Agent installiert, behält er seinen Zugang, solange der Server ihn kennt. Einem neu aufgesetzten Server meldet er sich neu an.

Schlägt die Anmeldung des Agents fehl, diagnostiziert der Installer selbst: DNS, TCP-Verbindung zum Server, TLS/Proxy, Zertifikats-Fingerabdruck.

### GPO, Intune
**System hinzufügen → Windows GPO** erzeugt einen Befehl mit längerer Gültigkeit für ein Startskript. Er passt auch für Intune oder eine Installation von Hand:
```
bastion-agent.exe install --server https://backup01:8443 --token XXXX-XXXX-XXXX --fingerprint <sha256>
```

### Deinstallation
- In der Weboberfläche **Systeme → Menü des Systems → System entfernen → Agent deinstallieren**
- Am Rechner: **Einstellungen → Apps → Installierte Apps → Bastion Backup Agent → Deinstallieren** oder `bastion-agent uninstall`

Der Agent meldet sich dabei beim Server ab. Das System nimmt an keinen Aufträgen mehr teil, seine Backups bleiben erhalten. Wird der Agent erneut verteilt, ist es mit seinem Verlauf wieder aktiv.

### Neu installierte und geklonte Systeme

Erkennt Bastion ein neu installiertes oder geklontes System, steht über der Liste unter **Systeme** ein Hinweis. Bei einer Neuinstallation übernimmt **Verlauf übernehmen** Backups, Aufträge und Gruppe des bisherigen Eintrags. Eine Kopie führt Bastion als eigenes System. Der Hinweis darauf lässt sich schließen, in den Details der Kopie und des Originals bleibt er stehen, solange beide in Bastion sind.

Haben mehrere Windows-Systeme dieselbe SID, etwa nach der Wiederherstellung als zusätzliche VM, steht auch das dort. Windows 11 ab 24H2 und Windows Server 2025 lehnen mit den Updates seit Herbst 2025 Anmeldungen zwischen solchen Systemen ab. Domänencontroller sind ausgenommen, sie haben die SID ihrer Domäne. Über der Liste lässt sich der Hinweis schließen. In den Details der betroffenen Systeme steht er, bis nur noch eines davon in Bastion steht.

---

## 5. Speicherziele

Unter **Speicher → Speicherziel hinzufügen**:

- **Festplatten:** Eingebaute Platten des Servers. Bastion erkennt sie, schlägt die passende Aufteilung vor, richtet sie ein und bindet sie nach jedem Start wieder ein.
- **Ordner:** Laufwerk oder Ordner, der auf dem Server schon eingehängt ist.
- **SMB/CIFS:** Freigabe eines NAS oder Windows-Servers, zum Beispiel `\\nas01\backup`, mit Benutzer und Passwort. Ein Domänenkonto als `FIRMA\sicherung` angeben. Der Server braucht mindestens SMB 2.1.
- **NFS:** Freigabe eines NAS, zum Beispiel `nas01:/volume1/backup`. Auf dem NAS die IP-Adresse des Bastion-Servers freigeben und root das Schreiben erlauben (`no_root_squash`, bei Synology „Squash: Keine Zuordnung“).
- **iSCSI:** Laufwerk (LUN) auf einem NAS oder Speichersystem.

### Festplatten einrichten

| Platten | Vorschlag | Ausfall |
|---|---|---|
| 1 | einzelne Platte | kein Schutz |
| 2 | Spiegelung (RAID 1) | eine Platte |
| 3 | RAID 5 | eine Platte |
| ab 4 | RAID 6, wahlweise RAID 5 oder RAID 10 | zwei Platten |

- Vorausgewählt sind leere, eingebaute Platten gleicher Größe. Die Platte mit dem Betriebssystem und alles, was gerade benutzt wird, steht nicht zur Wahl.
- **Neu einrichten löscht die gewählten Platten.** Mit **Daten behalten** bindet Bastion eine Platte oder ein RAID mit vorhandenen Backups wieder ein, zum Beispiel nach einer Neuinstallation des Servers.
- **Schon eingehängte Platten**, zum Beispiel aus `/etc/fstab`, stehen mit ihrem Ordner zur Wahl. Bastion verwendet sie so, wie sie sind, und löscht nichts.
- **Dateisystem:** ext4 ist empfohlen, weil es am einfachsten zu reparieren ist. Zur Wahl stehen auch XFS für sehr große Speicher und Btrfs mit eigenen Prüfsummen. Bastion prüft seine Backups bei jedem Dateisystem selbst. NTFS und exFAT gibt es hier nicht, sie eignen sich nicht als Speicher eines Linux-Servers.
- Das RAID ist das normale von Linux. Die Platten lassen sich deshalb an jedem Linux-Rechner lesen.
- Die Werkzeuge dafür (`mdadm`, `smartctl`, `mkfs.xfs`, `mkfs.btrfs`) liegen dem Paket bei. Internet ist nicht nötig.

**SMART-Werte** eingebauter Platten stehen auf der Übersicht und in den Einzelheiten des Speicherziels: Zustand, fehlerhafte Sektoren, Abnutzung, Temperatur, Betriebszeit. Bastion liest sie stündlich und weckt schlafende Platten dafür nicht. Auffällige Platten und ein RAID mit fehlender Platte meldet Bastion auf der Übersicht, im Monitoring und per E-Mail.

**Platte ausgefallen:** Backups und Wiederherstellungen laufen weiter. Neue Platte einbauen, in den Einzelheiten des Speicherziels **Platte ersetzen** wählen. Der Abgleich läuft im Hintergrund.

Ein RAID schützt vor dem Ausfall einer Platte, nicht vor Diebstahl, Brand oder Ransomware. Es ersetzt kein zweites Speicherziel auf einem anderen Gerät.

### iSCSI

Ein iSCSI-Laufwerk (LUN) liegt auf einem NAS, der Server benutzt es wie eine eingebaute Festplatte.

1. Auf dem NAS ein Ziel (Target) mit einem Laufwerk anlegen, das **nur** der Bastion-Server benutzt. Zwei Rechner am selben Laufwerk zerstören die Daten.
2. **Speicherziel hinzufügen → iSCSI**: Adresse des NAS eintragen, **Suchen**, Ziel wählen. Ist auf dem NAS eine Anmeldung (CHAP) eingestellt, Benutzer und Passwort angeben. **Verbinden**.
3. Dateisystem wählen und **Einrichten**. Liegen auf dem Laufwerk schon Backups, bindet **Daten behalten** sie wieder ein.

- Lässt das NAS nur bestimmte Rechner zu, dort den Namen (IQN) des Servers eintragen. Er steht auf dem Server in `/etc/iscsi/initiatorname.iscsi` und in der Fehlermeldung.
- Nach einem Neustart meldet sich Bastion selbst wieder an. Startet das NAS während eines Backups neu, wartet das Backup bis zu einer Stunde.
- Schutz vor Plattenausfall bietet das RAID im NAS.
- Der Server braucht das Paket `open-iscsi`. Bei Ubuntu Server ist es meist dabei, sonst: `sudo apt install open-iscsi`.
- Wer das Speicherziel entfernt, trennt damit auch die Verbindung. Das Laufwerk und seine Daten bleiben auf dem NAS.

### Freigaben

Freigaben verbindet Bastion selbst, auch nach einem Neustart. Zusätzliche Linux-Pakete sind nicht nötig. Das SMB-Passwort liegt verschlüsselt in der Datenbank, ändern lässt es sich über **Bearbeiten**. Ist das NAS nicht erreichbar, schlägt das Backup fehl, statt auf der Platte des Servers zu landen.

In einem LXC-Container darf Bastion keine Freigaben verbinden. Dort die Freigabe vom Host als Ordner bereitstellen und **Ordner** wählen.

Jeder Auftrag wählt sein Speicherziel. Gleiche Daten werden **je Speicherziel** nur einmal gespeichert.

**Empfehlung:** Mindestens ein Speicherziel auf einem **anderen Gerät** als dem Server betreiben.

Inhalt eines Speicherziels:
```
<Speicherziel>\
  packs\xx\*.pack       Packdateien: viele Chunks (verschlüsselt) je Datei, etwa 64 MB
  packs\xx\*.idx        Verzeichnis der Chunks eines Packs
  chunks\xx\xx\…        Chunks im Format bis 0.3.2 (eine Datei pro Chunk), siehe unten
  quarantine\           beschädigte Chunks aus der Integritätsprüfung
  snapshots\*.json      Beschreibungen der Backups
  server-backup\*.bsb   Server-Backups (siehe Kapitel 11)
```

**Packdateien (ab 0.4.0).** Bis 0.3.2 lag jeder Chunk in einer eigenen Datei. Das bedeutete pro Chunk ein Anlegen, ein Schreiben auf die Platte und ein Umbenennen sowie Hunderttausende kleiner Dateien, was besonders auf Netzwerkfreigaben bremst. Jetzt werden Chunks an Packdateien angehängt:

- Welche Chunks vorhanden sind, beantwortet der Server aus dem Arbeitsspeicher (rund 100 Byte je Chunk) statt mit einer Dateiabfrage.
- Auf die Platte gezwungen wird, bevor ein Backup angenommen wird, und zusätzlich alle 30 Sekunden. Ein angenommenes Backup verweist nie auf Daten, die ein Stromausfall noch nehmen könnte.
- Ein Pack beschreibt sich selbst. Fehlt sein Verzeichnis (`.idx`) oder wurde der Server beim Schreiben unterbrochen, liest er das Pack beim Start Satz für Satz, prüft jeden Chunk und schneidet einen unvollständigen Rest ab.

**Umstieg von 0.3.2.** Es ist nichts zu tun: Vorhandene Einzeldateien werden weiter gelesen und zur Deduplizierung genutzt. Die tägliche Bereinigung übernimmt sie in Packs und löscht die Einzeldateien, jeweils erst nachdem die Kopie sicher auf der Platte liegt. Der zusätzliche Platzbedarf dabei liegt bei einem Pack. **Ein Zurück auf 0.3.2 ist danach nicht mehr möglich**, weil ältere Versionen Packs nicht lesen.

**Bereinigung.** Sie läuft nachts und steht mit Ergebnis unter **Aktivitäten**, ebenso die Prüfung des gesamten Speichers. Von Hand: **Verwaltung → Updates und Wartung**. Sie wartet auf laufende Backups und Umzüge, neue beginnen erst danach. Deshalb räumt sie auch die Reste eines abgebrochenen Backups oder Umzugs sofort weg.

**Bereinigung mit Packs.** Ein Pack ohne benötigten Chunk wird gelöscht. Ein Pack, das zu mehr als 30 % aus nicht mehr benötigten Chunks besteht, wird umgepackt. Einzelne nicht mehr benötigte Chunks in einem sonst gebrauchten Pack bleiben bis dahin liegen; der freigegebene Platz kann deshalb etwas später erscheinen als früher.

**Verschieben:** Beim Wechsel des Speicherziels in einem Auftrag bietet Bastion an, vorhandene Backups mitzunehmen. Außerdem geht es über **Speicher → Menü des Speicherziels → Backups verschieben**, dort auch für Backups ohne Auftrag. Daten werden kopiert, im Ziel geprüft und erst dann umgestellt. Den alten Platz gibt die nächste Bereinigung frei.

**Speicherziel fehlt:** Ist eine Freigabe oder Platte nicht eingehängt, schreibt Bastion nichts in den leeren Ordner. Backups dorthin schlagen mit einer Meldung fehl und laufen weiter, sobald die Daten wieder da sind. Sind sie verloren, die Backups dieses Speicherziels löschen. Danach legt Bastion es neu an.

---

## 6. Backup-Aufträge

Unter **Aufträge → Auftrag erstellen** führt ein Assistent durch die Schritte:

1. **Systeme:** Name vergeben, ganze Systeme oder einzelne Ordner wählen und Systeme oder einzelne VMs auswählen. Bei einem Host nimmt **Alle VMs, auch künftige** jede neue VM von selbst auf. Zieht eine VM im Cluster auf einen anderen Host um, bleibt sie im Auftrag. Das gilt auch zwischen einzeln eingebundenen ESXi-Hosts. Den Host selbst nur auswählen, wenn auch sein eigenes System gesichert werden soll. Das enthält seine Volumes mit Laufwerksbuchstaben, nicht den gemeinsamen Cluster-Speicher (CSV).
2. **Speicherziel:** Wohin gesichert wird.
3. **Zeitplan:** manuell, einmalig, stündlich bis monatlich, nach einem anderen Auftrag oder als Cron-Ausdruck (`0 22 * * *` = täglich 22:00). Es gilt die Zeit des Servers.
4. **Aufbewahrung:** eine feste Anzahl oder das GFS-Prinzip mit täglichen, wöchentlichen und monatlichen Ständen. Ohne Anzahl bleiben alle Backups erhalten.
5. **Erweitert:** Bandbreite je System, Momentaufnahme sowie Laufwerke, Ordner und Dateien, die ausgelassen werden.
6. **Übersicht:** prüfen und anlegen.

- **Ganze Systeme und VMs** ist der Normalfall. Einzelne Dateien lassen sich auch daraus jederzeit zurückholen.
- **Einzelne Ordner** sichert nur die angegebenen Pfade, zum Beispiel `D:\Daten` oder `/srv/daten`. Ein defektes System lässt sich daraus nicht wiederherstellen. Fehlt ein Pfad auf einem System, sichert Bastion dort die übrigen und nennt ihn in der Meldung des Backups.
- **Durchsuchen** zeigt die Laufwerke, Ordner und Dateien des gewählten Systems. Der Agent liest sie in diesem Moment, auch während eines Backups. Das System muss dafür online sein. Für VMs, die über ihren Host gesichert werden, gibt es keinen Explorer.
- **Auslassen** kann man Laufwerke, Ordner und Dateien. Ein ausgelassener Ordner ist nach der Wiederherstellung leer vorhanden. Wer statt eines Pfads ein Muster eintippt, meint den gesicherten Ordner oder das Volume: `*.iso` lässt nur ISO-Dateien direkt darin aus.
- Auslagerungsdatei, Ruhezustand, temporäre Dateien und Update-Cache werden automatisch ausgelassen, beim Backup-Server selbst auch die lokalen Speicherziele.
- Bastion sichert die VMs eines Hosts in einem Vorgang. Ein zusätzlich gewählter Host bekommt einen eigenen Vorgang mit getrennter Aufbewahrung.
- Ist ein Rechner zur geplanten Zeit aus, versucht der Server **Wake-on-LAN**. Sonst läuft das Backup, sobald er online ist.
- **Gleichzeitige Backups** (Verwaltung → Allgemein) begrenzt die Last auf dem Server.
- Sofort sichern: **Jetzt starten** im Menü eines Auftrags oder **Backup starten** im Menü eines Systems.
- **Sortieren:** Unter **Backups** und **Systeme** sortiert ein Klick auf den Spaltenkopf, etwa nach Name, Zeitpunkt oder Größe. Bei **Backups** ist die Größe der Platz, den ein Backup neu auf dem Speicherziel belegt, bei Folgebackups also nur das Geänderte. Bei **Systeme** ist es die volle Größe der Dateien oder Platten beim letzten Backup. Ein zweiter Klick dreht die Reihenfolge um.
- **Notiz:** Beim Starten eines Backups oder später unter **Backups** im Menü eines Backups, zum Beispiel „Vor dem Update“. Sie steht unter dem Namen, lässt sich suchen und erscheint auch bei der Auswahl zum Wiederherstellen und im Rettungssystem.
- Unter **Backups** nimmt **Dauerhaft aufbewahren** ein Backup von der Aufbewahrung aus.

### Laptops

Laptops sind oft lange nicht mit dem Server verbunden. Das ist kein Fehler:

- Bis zur Frist unter **Verwaltung → Benachrichtigungen** (Standard 14 Tage) gelten sie weder als offline noch ihr Backup als überfällig. Erst danach meldet Bastion sie unter **Verwaltung → Zu erledigen**, per E-Mail und in der [Überwachung von außen](#20-überwachung-von-außen).
- Ein geplantes Backup wartet ohne Zeitgrenze und startet beim nächsten Verbinden. Bricht die Verbindung mitten im Backup ab, holt Bastion es ebenso nach. Schon übertragene Daten werden nicht noch einmal gesendet.

Der Agent erkennt Laptops selbst, ältere Agents erst nach ihrem Update. Von Hand geht es unter **Systeme → System bearbeiten → Geräteart**.

### Fehlgeschlagene Backups

Laufende Backups, Wiederherstellungen, Exporte und Umzüge lassen sich **pausieren** und in der **Bandbreite** begrenzen, 0 heißt unbegrenzt. Beides gilt nur für diesen Vorgang und wirkt nach wenigen Sekunden. Ein pausierter Vorgang belegt weiter seinen Platz unter den gleichzeitigen Backups. Voraussetzung ist ein Agent ab 0.8.0+rc15.

Unter **Aktivitäten → Verlauf** startet **Wiederholen** ein fehlgeschlagenes Backup erneut, mit den aktuellen Einstellungen des Auftrags. Der neue Vorgang hat eine eigene Nummer.

Nach einem Verbindungsabbruch, einem Neustart des Agents oder einer Zeitüberschreitung wiederholt Bastion das Backup selbst: nach fünf, dann zehn, dann fünfzehn Minuten. Wie oft, steht unter **Verwaltung → Allgemein → Wiederholungen nach Fehlern**. Dasselbe gilt für ein gespeichertes Backup, bei dem ein Dienst wie SQL Server nicht bereit war: Es bleibt erhalten, und nach einer halben Stunde folgt ein weiteres. Wiederherstellungen und abgebrochene Backups wiederholt Bastion nicht von selbst.

---

## 7. Wie ein Backup abläuft

1. Der Server teilt dem Agent den Auftrag beim nächsten Poll mit (inkl. vorherigem Backup als Basis).
2. **Snapshot**
   - **Windows:** VSS-Requester mit Writern, Backup-Typ *COPY*.
     - Alle Laufwerke eines Backups werden im selben Moment eingefroren. Daten und Protokoll einer Datenbank passen so auch auf verschiedenen Laufwerken zusammen, wenn beide im Backup sind.
     - SQL Server, Exchange, Hyper-V, Active Directory usw. schreiben ihre Daten vor dem Snapshot konsistent weg → **anwendungskonsistent**.
     - *COPY* kürzt keine Transaktionsprotokolle; andere Backup-Programme (z. B. SQL-Log-Backups) bleiben unbeeinflusst.
     - Das Auftragsprotokoll zeigt „VSS-Snapshot mit Writern (anwendungskonsistent)“.
     - Meldet ein einzelner Dienst einen Fehler, läuft das Backup weiter und nennt ihn in einer **Warnung**. Nur seine Daten sind dann absturzkonsistent.
     - Darf der SQL-Writer nicht an eine SQL-Server-Instanz, meldet Windows das nicht weiter. Es steht nur als `SQLWRITER` in der Ereignisanzeige.
     - Antwortet ein Dienst 10 Minuten lang nicht, sichert Bastion ohne die Writer und warnt. Eine Datenbank startet daraus wie nach einem Stromausfall.
     - Kann es später gelingen, folgt nach einer halben Stunde ein weiteres Backup ([Fehlgeschlagene Backups](#fehlgeschlagene-backups)).
     - Sind die Writer nicht nutzbar, fällt Bastion auf einen Snapshot ohne Writer zurück und schreibt eine **Warnung** (Datenbanken dann nur absturzkonsistent).
   - **Linux:** LVM- oder btrfs-Snapshot; ohne beides läuft das Backup ohne Snapshot mit Warnung.
3. **Lesen:** Unveränderte Dateien (Größe und Zeitstempel gleich) werden aus dem vorherigen Backup übernommen, ohne sie zu lesen. Nur geänderte Dateien werden gelesen und in Chunks zerlegt.
4. **Übertragen:** Der Agent fragt, welche Chunks dem Speicherziel fehlen, und lädt nur diese hoch.
5. **Abschluss:** Snapshot-Beschreibung an den Server, Index für den Backup-Browser wird erzeugt, Snapshot wird freigegeben.

---

## 8. Wiederherstellung

Unter **Backups** im Menü eines Backups **Wiederherstellen** wählen, dann die Art. Die Rechte dafür stehen unter [Rollen](#rollen).

### Dateien und Ordner
**Einzelne Dateien und Ordner** wählen, Dateien suchen oder im Verzeichnis anklicken.
- Ziel: ursprünglicher Ort oder ein anderer Ordner, auch auf einem anderen System.
- Für vorhandene Dateien festlegen: beide behalten, vorhandene behalten oder überschreiben.
- Verknüpfungen, die im Ziel schon liegen, werden nicht durchschrieben. Die betroffenen Dateien stehen als Fehler im Protokoll.
- In einem anderen Ordner entfallen unter Linux SUID-/SGID-Rechte, Gerätedateien und Sicherheitsattribute (`security.*`), und der Zielordner behält seine eigenen Rechte.
- Geöffnete Dateien ersetzt Bastion beim nächsten Neustart.
- Einzelne Dateien und Ordner (als ZIP) lassen sich direkt herunterladen.
- Die Suche geht über das ganze Volume: `rechnung`, `*.pdf`.

### Ganzes System
**Ganzes System** wählen, dann den Weg:

- **Rettungsmedium:** für neue Hardware oder wenn der Rechner nicht mehr startet. Nach dem Start zeigt Bastion einen Code, der am [Rettungssystem](#bedienung) eingegeben wird.
- **Laufendes System zurücksetzen:** Der Rechner startet selbst in das Rettungssystem und wird überschrieben. Neustart und Hinweis für angemeldete Benutzer sind einstellbar.

**Ablauf im laufenden Betrieb:**
1. Der Agent lädt WinPE, bindet Netzwerk- und Speichertreiber des Rechners ein und richtet einen **einmaligen** Start ein (Windows: BCD-Ramdisk + `bootsequence`, Linux: `grub-reboot`).
2. Der Agent speichert dabei die **aktuellen Netzwerkeinstellungen** (IP, Präfix, Gateway, DNS je Netzwerkkarte) im Auftrag.
3. Nach der Vorwarnzeit startet der Rechner neu in die Rettungsumgebung (läuft im RAM).
4. **Netzwerk in der Rettungsumgebung:**
   - Karten mit vorher fester IP bekommen diese sofort.
   - Sonst DHCP (bis 25 s), danach Rückfall auf die zuletzt bekannte Adresse.
   - Ist der Server trotzdem nicht erreichbar: Menü mit „Netzwerk einstellen“, „Erneut verbinden“, „Neustart in das bisherige System“. Die Festplatte ist bis dahin unverändert.
5. Partitionieren, Image einspielen, bootfähig machen, Neustart. Fortschritt live in der Weboberfläche.

**Andere Plattengröße:** Nötig sind die belegten Daten + 10 % Reserve (mindestens 1 GB) + Boot-Partitionen. Bei größeren Platten wächst die Systempartition mit. BIOS/MBR ↔ UEFI/GPT wird bei Windows automatisch angepasst. Linux braucht dieselbe Firmware wie vorher, sonst bricht das Rettungssystem ab, bevor es etwas löscht. Im alten BIOS-Modus startet Windows nur von Platten mit MBR, dort bleibt alles über 2 TB frei.

**Linux:** War bei LVM vorher Platz in der Volume-Gruppe frei, bleibt auch danach genug für Snapshots. Auslagerungsdateien sind nicht im Backup. Auf ext4 und xfs legt Bastion sie neu an, mit höchstens 2 GB.

**Mehrere Platten:** Am Rettungsmedium fragt Bastion nach der Systemplatte zu jeder weiteren Platte des Backups, auf welchen Datenträger sie soll. Mit Esc bleibt sie weg, und die übrigen Datenträger bleiben unverändert. Startet die Wiederherstellung aus dem laufenden System, wird nur die Systemplatte geschrieben. Was fehlt, lässt sich danach als Dateien zurückholen.

**Windows-Reparaturumgebung (WinRE):** Die Wiederherstellungspartition von Windows wird nicht mit angelegt. Windows läuft ohne sie, bei Startproblemen hilft das Rettungssystem.

**Tipp:** Ist der Zielrechner ein Klon eines noch laufenden Systems, vor dem ersten Start das Netzwerk trennen (gleicher Name/IP).

### Virtuelle Maschine
**Als neue virtuelle Maschine** wählen, dann Zielhost, Namen, Speicher und Netzwerk:

- **Test:** ohne Netzwerk
- **Neue Maschine:** Das Original bleibt in Betrieb. Ein Systemabbild, auch ein importiertes, kann dabei gleich ans Netzwerk. Eine VM aus dem Backup eines Hosts erst im Gast umbenennen, dann verbinden.
- **Original ersetzen:** Das Original muss seit zehn Minuten aus sein.

**Speicher auf dem Host** legt fest, auf welchem Laufwerk oder Datenspeicher die VM liegt. Bei Hyper-V steht der im Hyper-V-Manager eingestellte Ordner vorn, auf anderen Laufwerken entsteht der Ordner `Hyper-V`. Bei ESXi steht dabei, ob es eine SSD oder eine Festplatte ist, und eine SSD mit genug Platz ist vorgewählt: ESXi schreibt neue Bereiche doppelt, auf einer alten Festplatte dauert die Wiederherstellung dadurch mehr als doppelt so lange.

**Kleinerer Speicher:** Die Platten einer VM behalten ihre Größe, belegen aber nur so viel, wie Daten darin sind. Der Speicher darf deshalb kleiner sein als die Platten. Bastion weist darauf hin, denn wächst die VM später weiter, kann er volllaufen. Ausnahme ist Proxmox mit LVM ohne Thin: Dort muss die volle Größe frei sein.

**Arbeitsspeicher:** Der Dialog zeigt, wie viel der Host höchstens vergeben kann. Bei Hyper-V ist das weniger, als Windows frei nennt, weil Hyper-V einen Teil für den Host zurückhält.

**Abgebrochen?** Scheitert die Wiederherstellung, entfernt Bastion die halb angelegte VM samt Platten. Geht ein Hyper-V-Host mittendrin aus, holt der Agent das nach seinem nächsten Start nach. Fertige VMs und Ordner, die Bastion nicht selbst angelegt hat, bleiben unberührt.

Ziel ist ein Hyper-V- oder Proxmox-Host mit Agent. Auch ein gesichertes physisches System lässt sich so als VM starten. Welche Quelle zu welchem Ziel passt: [VMs und Systemabbilder](docs/WIEDERHERSTELLUNG.md).

### Exportdatei: Backup ohne Verbindung zum Server

Eine Exportdatei (`*.bastion`) enthält ein Backup vollständig, auf Wunsch mit Passwort geschützt. Sie hilft überall, wo Rechner und Bastion-Server nicht miteinander sprechen können, und eignet sich zum Weglegen, zum Beispiel auf Band.

| Aufgabe | So geht es |
|---|---|
| Backup in eine Datei schreiben | **Backups** → Menü des Backups → „Exportieren“. Ziel ist der Browser-Download oder ein Ordner des Servers, etwa eine USB-Platte (nur Administratoren). Beim Backup eines Hosts lässt sich eine einzelne VM wählen |
| System daraus wiederherstellen | Datei ins Hauptverzeichnis einer Platte oder in einen Ordner darin legen, Rechner vom [Rettungssystem](#bedienung) starten, „Von Datenträger wiederherstellen“. Netzwerk und Server sind nicht nötig |
| Rechner ohne Verbindung und ohne Agent sichern | Vom Rettungssystem starten, [„Diesen Rechner sichern“](#rechner-ohne-agent-sichern) |
| Laufenden Rechner ohne Verbindung sichern | Agent-Programm auf eine USB-Platte kopieren und auf dem Rechner als Administrator bzw. root `bastion-agent backup-file --to E:\` ausführen. Eine Installation ist nicht nötig. Mit `--path` werden nur einzelne Ordner gesichert |
| Datei auf einen Server übernehmen | **Backups** → „Datei importieren“, vom eigenen Computer oder von einem Pfad auf dem Server. Danach verhält sie sich wie jedes andere Backup |
| Datei prüfen | `bastion-agent check-file DATEI` liest alles und vergleicht die Prüfsummen |

- **Das Passwort steht nirgends auf dem Server.** Ohne es ist eine geschützte Datei wertlos. Mindestens 12 Zeichen.
- **Ohne Passwort:** Beim Export „Mit Passwort schützen“ abwählen, im Rettungssystem das Feld leer lassen und mit JA bestätigen. Dann kann jeder, der die Datei bekommt, alles lesen. Außer Haus gehört sie nicht.
- Die Datei enthält immer alles, was zum Backup gehört, auch bei einem Folge-Backup.
- **Abgebrochener Download:** In der Download-Liste des Browsers „Fortsetzen“ wählen. Das geht 24 Stunden lang, solange das Backup nicht gelöscht und der Server nicht neu gestartet wird.
- FAT32 erlaubt nur Dateien bis 4 GB. USB-Platten mit NTFS oder exFAT formatieren.
- Eine unvollständig kopierte oder veränderte Datei wird abgelehnt. Während des Schreibens heißt sie `….teil`.
- Beim Import ordnet Bastion das Backup dem bekannten System zu. Kennt es das System nicht, legt es einen Eintrag ohne Agent an. Ein Backup, das schon vorhanden ist, wird nicht doppelt importiert.
- Fehlt ein Menüpunkt im Rettungssystem, ist das Medium älter als er. Bitte neu herunterladen.
- USB-Platten gehören nie zum Backup des Systems, interne Platten schon.
- Datei-Backups lassen sich nur über einen Server zurückholen, das Rettungssystem stellt ganze Systeme und VMs wieder her.

---

## 9. Rettungssystem (WinPE / Linux / PXE)

### Welches Medium?

**Meist reicht das Linux-Medium.** Es sichert und spielt Linux und Windows zurück, bringt die Treiber für gängige Netzwerkkarten und Platten mit und startet auch mit Secure Boot. Es liegt dem Server fertig bei.

| | Linux-Medium | Windows-Medium (WinPE) |
|---|---|---|
| Linux sichern und wiederherstellen | ja | nein |
| Windows sichern und wiederherstellen, UEFI und alter BIOS-Modus | ja | ja |
| Laufwerke mit ReFS oder Datendeduplizierung | nein | ja |
| BitLocker-Laufwerke sichern | ja, mit Wiederherstellungsschlüssel | ja, mit Wiederherstellungsschlüssel |

Das Linux-Medium spielt auch Backups zurück, die der Agent unter Windows gemacht hat. Beim Wiederherstellen als VM startet Bastion es immer selbst, WinPE ist dafür nicht nötig.

### Linux-Medium herunterladen

Es liegt dem Server-Paket fertig bei. Weder der Server noch der Rechner braucht dafür Internet.

1. **Verwaltung → Rettungssysteme** → „ISO herunterladen“.
2. Die ISO auf einen USB-Stick schreiben (z. B. mit Rufus oder Ventoy) oder in eine VM einlegen.

Beim Herunterladen trägt der Server seine Adresse und den Fingerabdruck seines Zertifikats ein. Die Adresse steht auf der Seite. Es ist die „Adresse für Agenten“ aus **Verwaltung → Allgemein**. Fehlt sie dort, nimmt der Server die Adresse, unter der ihn der Browser geöffnet hat. Im Rettungssystem lässt sie sich unter „Server-Adresse ändern“ anpassen.

Welche Debian-Pakete enthalten sind und unter welchen Lizenzen, steht auf dem Medium im Ordner `lizenzen`.

### WinPE bauen

WinPE dürfen wir nicht fertig mitliefern. Es entsteht auf einem Windows-PC mit Internet, der Bastion-Server braucht keines:

1. **Verwaltung → Rettungssysteme** → „Build-Paket herunterladen“. Es enthält das Bauskript, den aktuellen Agent und Adresse und Zertifikat-Fingerabdruck dieses Servers.
2. Auf den PC bringen und entpacken. Er muss den Bastion-Server nicht erreichen. `bauen.cmd` als Administrator starten:
   - Fehlen Windows ADK oder WinPE-Add-on, lädt und installiert es sie von Microsoft. Ebenso die Treiber für gängige Netzwerkkarten von Intel und Realtek, USB-Netzwerkadapter und Intel VMD.
   - Dazu kommen die Netzwerk- und Plattentreiber des PCs, auf dem gebaut wird. Weitere Treiber (z. B. RAID-Karten) vorher in den Ordner `treiber` legen.
3. Das Ergebnis `bastion-rescue-winpe-upload.zip` unter **Rettungssysteme** → „WinPE hochladen“ auswählen.

Bastion prüft beim Hochladen, dass die Datei mit dem Build-Paket dieses Servers gebaut wurde (Zertifikat-Fingerabdruck) und dass die Dateien das richtige Format haben. Erst dann ersetzt es die vorhandenen Dateien. Die Seite zeigt, mit welcher Agent-Version das Rettungssystem gebaut wurde, und warnt, wenn es veraltet ist. Denselben Hinweis gibt es vor jeder Wiederherstellung, die das Rettungssystem braucht.

- Findet WinPE keine Netzwerkkarte, lädt es den Treiber aus dem Windows auf der Platte des Rechners. Fehlt er auch dort, zeigt es die Kennung der Karte an.
- Neu bauen ist nur nötig für neue Treiber oder wenn sich Adresse oder Zertifikat des Servers ändern.
- Warnungen „Optionale WinPE-Pakete nicht hinzugefügt“ sind unkritisch. Nur ohne `WinPE-SecureStartup` lassen sich keine BitLocker-Laufwerke sichern.

### Aktualisierung

Ein Rettungssystem ab 0.8.0+rc11 holt sich beim Start die aktuelle Fassung vom Server. Ein USB-Stick bleibt deshalb nach Updates brauchbar. Es nimmt sie nur an, wenn der Server das hinterlegte Zertifikat zeigt. Ohne Verbindung läuft es mit der eigenen Fassung weiter. Passt diese nicht zum Server, steht das am Rechner, bevor etwas überschrieben wird.

### Netzwerkstart

Rechner starten das Linux-Rettungssystem ohne USB-Stick. Alles Nötige liegt dem Server bei, Internet braucht er dafür nicht.

1. **Verwaltung → Rettungssysteme → Netzwerkstart einschalten** und speichern. Es gilt sofort. Die Seite zeigt, auf welcher Adresse er läuft, oder was ihn hindert, zum Beispiel ein belegter Port.
2. Den Rechner vom Netz starten (Startmenü der Firmware, oft F12). Er landet ohne Rückfrage im Rettungssystem und kennt den Server schon.

- **Achtung:** Rechner, die zuerst vom Netz starten, landen bei jedem Start im Rettungssystem, solange der Netzwerkstart an ist. Danach also wieder ausschalten oder in der Firmware die Festplatte nach vorn stellen.
- Er geht mit UEFI, auch mit Secure Boot, und mit altem BIOS. Der Rechner braucht mindestens 2 GB Arbeitsspeicher.
- Der vorhandene DHCP-Server bleibt unverändert: Bastion nennt den Rechnern nur den Startserver (proxyDHCP). Rechner und Server müssen dafür im selben Netz sein. Sonst im DHCP-Server die Optionen 66 und 67 eintragen, die Werte stehen unter „Erweitert“.
- Hat der Server mehrere Netze, dort auch die richtige IP-Adresse angeben.
- WinPE startet nicht über das Netz, nur von USB-Stick oder ISO.

### Bedienung
Vollbild-Oberfläche, Pfeiltasten, Enter, Esc. Tastatur Deutsch (umschaltbar auf US).

| Menüpunkt | Zweck |
|---|---|
| Von Datenträger wiederherstellen | [Exportdatei](#exportdatei-backup-ohne-verbindung-zum-server) von einer Platte dieses Rechners, ohne Netzwerk. Der Datenträger mit der Datei wird nicht als Ziel angeboten |
| Backup auswählen | als Bastion-Administrator anmelden, links Rechner oder VM wählen, rechts das Backup. Jedes Backup lässt sich auf jedem Rechner wiederherstellen. Gibt es eins von diesem Rechner, steht es oben. Tippen sucht nach Name, System, Datum oder Plan |
| Wiederherstellungs-Code | 8-stelligen Code aus der Weboberfläche ([Ganzes System](#ganzes-system) → Rettungsmedium) eingeben |
| Von Netzwerkfreigabe wiederherstellen | Exportdatei von einem NAS oder Server, ohne Bastion-Server |
| Diesen Rechner sichern | [Backup ohne Agent](#rechner-ohne-agent-sichern) auf eine Platte, eine Freigabe oder den Bastion-Server |
| Netzwerk einstellen | DHCP oder statisch (IP/Präfix, Gateway, DNS) |
| Server-Adresse ändern | falls der Server umgezogen ist |
| Tastatur umschalten | DE ↔ US |
| Beenden | Eingabeaufforderung zur Diagnose (`wpeutil reboot` zum Neustart) |

Vor dem Start: Zusammenfassung mit neuem Partitionsplan und rote Sicherheitsabfrage („JA“).

### Rechner ohne Agent sichern

Das Rettungssystem sichert den Rechner, auf dem es läuft. Installiert wird nichts, das System darauf bleibt unverändert. Das passende Medium zeigt [die Übersicht](#welches-medium).

1. Rechner vom Rettungsmedium starten, „Diesen Rechner sichern“ wählen.
2. Laufwerke wählen. Alle internen sind angekreuzt, die Leertaste wählt einzelne ab. Was zum Starten nötig ist, kommt immer mit.
3. Ziel wählen:

| Ziel | Ergebnis | Voraussetzung |
|---|---|---|
| USB-Platte oder andere Platte | [Exportdatei](#exportdatei-backup-ohne-verbindung-zum-server) im Hauptverzeichnis | NTFS oder exFAT, kein Netzwerk nötig. Eine leere oder andere USB-Platte steht als „Neu formatieren“ in der Liste, dabei geht ihr Inhalt verloren |
| Netzwerkfreigabe | Exportdatei im angegebenen Ordner | `\\server\freigabe\ordner` mit Benutzer und Passwort, unter Linux auch NFS als `server:/pfad` |
| Bastion-Server | Backup im Standardspeicher, auch zu einem System, das es dort schon gibt. Übertragen wird nur, was der Server noch nicht hat | Benutzer mit der Rolle Administrator oder Backup-Operator |

4. Zusammenfassung prüfen und starten. Eine Datei lässt sich danach gleich prüfen.

- **Windows vorher ganz herunterfahren:** `shutdown /s /t 0`. Nach „Herunterfahren“ mit Schnellstart ist Windows nur im Ruhezustand. Bastion weist darauf hin.
- **BitLocker:** Bastion fragt nach dem 48-stelligen Wiederherstellungsschlüssel. Das Backup enthält die Daten entschlüsselt, die Datei selbst ist mit ihrem Passwort verschlüsselt. Nach dem Wiederherstellen BitLocker neu einschalten.
- Nicht möglich sind Linux-Systeme mit LUKS oder Software-RAID und Laufwerke auf mehreren Platten (Speicherplätze, übergreifende Volumes).
- Ist das Ziel ein Laufwerk desselben Rechners, wird es selbst nicht mitgesichert.
- Der Eintrag auf dem Server hat keinen Agent. Ein Backup aus dem Rettungssystem wiederholt Bastion nicht von selbst.

---

## 10. Restore-Prüfung

Beantwortet die Frage „Lässt sich dieses Backup im Ernstfall wirklich zurückspielen?“, ohne etwas zu schreiben.

Ablauf (auf dem Server, als eigener Vorgang):
1. Alle Verzeichnisbäume werden gelesen.
2. **Jeder** Datenblock wird gelesen, entschlüsselt und gegen seine Prüfsumme geprüft.
3. Bei Image-Backups zusätzlich:
   - Datenträger-Layout vorhanden (nötig für leere Festplatten)
   - Windows: `Windows\System32\config\SYSTEM`, `ntoskrnl.exe`, `winload.efi`/`winload.exe`
   - Linux: `/etc/fstab`, Kernel `/boot/vmlinuz*`

Ergebnis:
- **Geprüft**, **Nicht geprüft** oder **Beschädigt** unter **Backups**, Einzelheiten nach einem Klick auf das Backup
- bei Fehlern E-Mail-Benachrichtigung (wie bei fehlgeschlagenen Backups)
- Ist der Speicherort nicht erreichbar, scheitert nur die Prüfung. Das Backup behält sein letztes Ergebnis und kommt am nächsten Tag wieder dran.

Starten:
- von Hand: **Backups** → Menü des Backups → **Integrität prüfen**
- automatisch in zwei Teilen:
  - **Nach jedem Backup** prüft der Server die Punkte 1 und 3 und ob alle Datenblöcke vorhanden sind. Das kostet kaum Zeit.
  - **Jede Nacht** liest er einen Teil der gespeicherten Daten, die am längsten nicht geprüften zuerst. So wird jeder Block einmal in 90 Tagen gelesen, auch wenn ihn viele Backups brauchen. Laufende Backups und Wiederherstellungen haben Vorrang. Was bis zum Ende des Zeitfensters (Standard 04:30 bis 07:00 Uhr) nicht fertig wird, kommt in der nächsten Nacht dran. Findet er einen Schaden, kennzeichnet er alle betroffenen Backups.

Zeitfenster und Tage stehen unter **Verwaltung → Updates und Wartung**. War der Server in der Nacht aus, holt er die Prüfung tagsüber nicht nach. Für einen Server, der nachts immer aus ist, das Zeitfenster in den Tag legen.

Dauer: etwa 1,5 Minuten für ein 13-GB-Image (abhängig von Speicherziel und CPU). Von Hand gestartete Prüfungen laufen nacheinander.

**Gesamten Speicher prüfen** (Verwaltung → Updates und Wartung) liest dagegen alle Chunks aller Speicherziele, unabhängig von einzelnen Backups.

---

## 11. Server-Backup und Notfall-Wiederherstellung des Servers

### Warum
Die Backups sind mit `keys\repo.key` verschlüsselt. Geht der Server verloren (Hardwaredefekt, Ransomware) und mit ihm Schlüssel und Datenbank, sind **alle Backups wertlos** – auch die auf dem NAS.

### Was gesichert wird
Eine Datei `bastion-server-JJJJMMTT-hhmmss.bsb` mit:
- Datenbank (konsistente Kopie im laufenden Betrieb)
- `repo.key`, `signing.key`, `vault.key`
- TLS-Zertifikat und -Schlüssel (damit die Agents dem neuen Server vertrauen)

Die Datei ist mit einem **eigenen Passwort** verschlüsselt (scrypt + AES-256-GCM).

### Einrichten
**Verwaltung → Updates und Wartung → Server-Backup**:
1. Passphrase festlegen (mind. 12 Zeichen). **Getrennt vom Server aufbewahren** (Passwort-Safe, Tresor). Ohne sie ist das Backup nutzlos.
2. Uhrzeit wählen (Standard 02:15).
3. „Jetzt sichern“ für ein erstes Backup.

Danach wird täglich in **jedes** Speicherziel unter `server-backup\` geschrieben; die letzten 14 bleiben erhalten. Bastion warnt, wenn alle Kopien nur auf dem Server selbst liegen. „Herunterladen“ liefert ein aktuelles Backup zum Ablegen an einem weiteren Ort.

### Notfall: Server neu aufbauen
1. Neuen Server installieren, möglichst mit **derselben IP-Adresse bzw. demselben DNS-Namen**.
2. Speicherziele unter denselben Pfaden erreichbar machen.
3. Als root ausführen. Beim Debian-Paket vorher den Dienst anhalten (`sudo systemctl stop bastion-server`) und `-force` anhängen, denn die Installation hat schon eine leere Datenbank angelegt. Solange der Server läuft, lehnt der Befehl ab:
   ```bash
   bastion-server restore -from /mnt/nas/bastion -data /var/lib/bastion-server
   ```
   - `-from`: Ordner eines Speicherziels (das neueste Backup wird gewählt) oder eine `.bsb`-Datei
   - Passwort wird abgefragt (oder Umgebungsvariable `BASTION_RESTORE_PASSPHRASE`)
   - `-force`: vorhandene Daten überschreiben (alte Dateien werden in `*.before-restore-*` umbenannt)
   - Netzwerkfreigaben vorher einhängen
4. Dienst starten: beim Debian-Paket `sudo systemctl start bastion-server`, sonst einrichten:
   ```bash
   bastion-server -install-service -data /var/lib/bastion-server
   ```
5. Beim ersten Start übernimmt der Server automatisch alle Backups, die **nach** dem Server-Backup entstanden sind (aus `snapshots\*.json` der Speicherziele, nur wenn alle Datenblöcke vorhanden sind).
6. Agent-Programme bereitstellen, Rettungssystem neu herunterladen und WinPE neu bauen. Das Debian-Paket bringt die Agent-Programme mit, sonst übernimmt sie `bastion-server update` ([Kapitel 17](#17-wartung-und-updates)).

Die Agents verbinden sich von selbst wieder, sobald der Server unter der alten Adresse erreichbar ist (gleicher Zertifikats-Fingerabdruck).

### Testen
Den Ablauf regelmäßig auf einer Test-VM durchspielen: `restore` in ein leeres Datenverzeichnis, Server starten (ggf. mit anderem `-listen`-Port), Backups im Browser öffnen.

---

## 12. Weboberfläche

| Seite | Inhalt |
|---|---|
| Übersicht | Cluster, Nodes und Systeme mit eigenem Agent mit Zustand, Speicherbelegung, Backups der letzten 30 Tage, CPU, Arbeitsspeicher, Netzwerk und Festplatten des Servers in der letzten Stunde. Bei den Festplatten stehen Tempo, Auslastung der am stärksten beschäftigten Platte und Zugriffe je Sekunde (IO/s). Darunter die SMART-Werte |
| Systeme | Nach Cluster gruppiert, VMs ausklappbar. Am Host gelöschte VMs mit Backups stehen dort noch sieben Tage als „Gelöscht“, solange lässt sich ihr Backup von dort wiederherstellen. Schnellfilter (mit eigenem Agent, Hyper-V, Proxmox, VMware, offline, Backup überfällig, Update verfügbar), System hinzufügen, Einzelheiten |
| Aktivitäten | Laufende Vorgänge, Verlauf mit Protokoll, abbrechen und wiederholen. Der Filter **Wiederherstellungen** zeigt, welches Backup wann wohin zurückgespielt wurde. Ein Klick darauf nennt Quelle und Ziel mit Hardware und Seriennummer, **CSV exportieren** legt alle Treffer ab |
| Aufträge | Aufträge anlegen, ändern und starten, Zeitplan |
| Backups | Backup-Stände, Tests, Acronis-Import |
| Speicher | Speicherziele, Belegung |
| Verwaltung | Allgemein, Zu erledigen, Benutzer, Freigaben, Protokolle, Benachrichtigungen, Zertifikate, Updates und Wartung, Rettungssysteme |
| Handbuch | Dieses Handbuch mit Suche, zum Drucken oder Speichern als PDF |

- Die Seiten aktualisieren sich von selbst.
- Ein Klick auf einen Namen zeigt die Einzelheiten, das Dreipunktmenü die möglichen Aktionen.
- Das Suchfeld oben (Strg+K) findet Seiten, Systeme, Speicherziele, Aufträge und Stellen in diesem Handbuch. Pfeiltasten wählen einen Treffer, Enter öffnet ihn.
- Suche, Filter und Sortierung einer Liste stehen in der Adresse. Als Lesezeichen oder Link geöffnet, zeigt sie dieselbe Auswahl. Wer über das Menü zurückkommt, findet die Seite so vor, wie er sie verlassen hat. Ein zweiter Klick auf den Menüpunkt setzt sie zurück.
- Gehen beim Verlassen einer Seite oder beim Schließen eines Fensters Eingaben verloren, fragt Bastion vorher nach.
- Schrift und Abstände wachsen mit dem Fenster. Unter dem eigenen Namen oben rechts lassen sich **Anzeigegröße** und **Erscheinungsbild** (hell oder dunkel) fest wählen, jeweils für diesen Browser.
- Unter **Verwaltung → Zu erledigen** steht nur, was gerade nicht in Ordnung ist. Eine Meldung verschwindet mit ihrer Ursache. Die Glocke oben führt auf jeder Seite dorthin. Ihre Zahl zählt nur, was seit dem letzten Blick in die Liste dazugekommen ist, je Benutzer und Browser.
- Ein System gilt als **Backup überfällig**, wenn das letzte Backup älter ist als unter **Verwaltung → Benachrichtigungen** eingestellt. Ein aktuelles Backup ist noch kein Beweis, dass es sich zurückspielen lässt. Dafür gibt es die [Restore-Prüfung](#10-restore-prüfung) und die [Tests](#wiederherstellungstest-je-system).

### Rollen

| Rolle | Darf |
|---|---|
| Auditor | alles ansehen, nichts ändern |
| Backup-Operator | sichern, prüfen, Dateien wiederherstellen |
| Restore-Operator | Dateien, Systeme und VMs wiederherstellen, Backups prüfen und exportieren |
| Administrator | alles außer den Punkten der nächsten Zeile |
| Superadministrator | zusätzlich Rollen ändern, Administratoren anlegen und entfernen, Active Directory, Löschschutz, Abmeldezeit |

- Das erste Konto ist Superadministrator. Beim Update auf diese Version werden vorhandene Administratoren einmalig zu Superadministratoren. **Achtung:** Ältere Versionen kennen diese Rolle nicht. Vor einem Schritt zurück ein Server-Backup von vor dem Update bereithalten.
- Eine Rolle nachträglich ändern: **Verwaltung → Benutzer → Aktionen → Rolle ändern**. Das Konto wird dabei abgemeldet. Die eigene Rolle ändert ein anderer Superadministrator, bei Konten aus Active Directory bestimmt sie die Gruppe.
- Ein lokaler Superadministrator bleibt immer bestehen, damit die Anmeldung auch ohne Domäne klappt.
- Ohne Eingabe endet die Sitzung nach 30 Minuten (`session_idle_minutes`). Die automatische Aktualisierung der Seite zählt nicht als Eingabe.

### Anmeldung mit Active Directory

**Verwaltung › Benutzer › Active Directory:** Domäne, Domänencontroller und je Rolle eine Gruppe eintragen, speichern und mit einem Konto testen. Das kann nur ein Superadministrator.

- Anmelden geht mit `name`, `name@domäne` oder `DOMÄNE\name`. Ein lokales Konto gleichen Namens hat Vorrang.
- Verschachtelte Gruppen zählen mit, die primäre Gruppe eines Kontos (meist „Domänen-Benutzer“) nicht. Wer in mehreren Gruppen ist, erhält die höchste Rolle.
- Die Verbindung ist immer verschlüsselt: LDAPS (636), sonst StartTLS (389). Der Domänencontroller braucht dafür ein Zertifikat. Vertraut ihm der Server nicht, nennt die Testmeldung den Fingerabdruck. Diesen am Domänencontroller vergleichen und dann auf **Zertifikat vertrauen** klicken.
- Bastion speichert kein Domänenpasswort. Die Rolle wird bei jeder Anmeldung neu bestimmt. Eine Änderung im AD wirkt also erst bei der nächsten Anmeldung. Soll jemand sofort draußen sein, das Konto unter **Benutzer** entfernen.

### Löschschutz

**Verwaltung › Freigaben › Löschschutz**

- **Freigabe durch eine zweite Person** (eingeschaltet): Wer ein Backup von Hand löscht, stellt einen Antrag. Ein anderer Administrator genehmigt ihn unter **Freigaben**. Den eigenen Antrag kann man nur zurückziehen. Auch das Abschalten braucht diese Freigabe. Sie greift, sobald es zwei Administratoren gibt. Wer allein ist, löscht nach einer Rückfrage sofort. Ein lokales Konto darf nur genehmigen, wenn es schon vor dem Antrag Administrator war.
- **Sperrfrist** (aus): Neue Backups lassen sich so viele Tage nicht löschen, auch nicht mit Freigabe oder durch die Aufbewahrungsregel. Der Speicherbedarf steigt entsprechend. Eine spätere Änderung gilt nur für neue Backups. Die Tage zählt Bastion unabhängig von der Uhrzeit: Die Uhr zu verstellen oder einen anderen Zeitserver einzutragen, verkürzt die Frist nicht. War der Server ausgeschaltet, zählt davon höchstens ein Tag je Neustart, die Frist kann also später enden.
- Aufbewahrungsregeln löschen ohne Freigabe.
- Der Schutz gilt in Bastion. Wer Zugriff auf den Server selbst oder das Speicherziel hat, kann Dateien weiterhin löschen.

### Wiederherstellungstest je System

Unter **Backups → Tests** wählen Administratoren System und Testart. Jede Testart hat einen eigenen Verlauf und Zeitplan. Die Datenprüfung liest das neueste Backup der gewählten Art vollständig und prüft die Prüfsummen auf dem Bastion-Server. Sie schreibt keine Dateien zurück und bestätigt keinen Systemstart. Bei Host-Backups steht der Starttest am jeweiligen Gast zur Verfügung.

Für **Systemabbild starten** benötigt der Testhost zusätzlich ein Rettungsnetz mit DHCP und Zugriff auf Bastion sowie das passende Rettungsmedium. Nur während der Wiederherstellung hat das Rettungssystem Netzwerkzugriff. Vor dem Start des wiederhergestellten Systems entfernt der Agent das Rettungsmedium und alle Netzwerkkarten. Die Testkopie bekommt zwei CPUs und 2 GB RAM für Linux oder 4 GB für Windows.

### Isolierter VM-Starttest

Unter **Backups → Tests** („VM starten“) können Administratoren das neueste Backup eines Gasts einmalig, täglich oder an einem Wochentag prüfen. Die Uhrzeit gilt in der angezeigten Serverzeitzone. Der Test folgt der VM-ID auch nach Umbenennungen.

1. Einen Online-Testhost mit aktualisiertem Agent auswählen. Für Proxmox zusätzlich den Plattenspeicher festlegen. Hyper-V verwendet den lokalen Standardpfad ohne Clusterrolle.
2. **Jetzt testen** oder **Zeitplan anlegen** wählen. Prüfen, ob genug Platz für den virtuellen Umfang der Testplatten und den Startspeicher der VM verfügbar ist. Der Agent verlangt jeweils 1 GB Reserve.
3. Der Agent stellt die gesicherten Platten in einer neuen VM mit zufälligem Namen unter `btest-` ohne Netzwerkkarten wieder her. Nach dem Start wartet er höchstens fünf Minuten auf eine Antwort des QEMU-Gastagenten oder den Hyper-V-Heartbeat. Ein fehlender Gastdienst kann auch bei einem laufenden Betriebssystem zu einem negativen Ergebnis führen. Anwendungen und Netzwerkdienste werden dabei nicht geprüft.
4. Der Agent entfernt die Testkopie nach dem Versuch auch bei Abbruch oder Fehler. Nach einem Ausfall des Hosts oder des Agents den im Protokoll genannten Namen und die Testplatten kontrollieren. Status und Protokoll stehen unter **Aktivitäten**.

---

## 13. Einstellungen (Referenz)

Einstellungen ohne Eintrag in der letzten Spalte fehlen in der Oberfläche. Ein Administrator setzt sie über die Schnittstelle (`PUT /api/settings`).

| Schlüssel | Standard | Bedeutung | Unter **Verwaltung** |
|---|---|---|---|
| `public_url` | automatisch | Adresse, unter der Agents den Server erreichen | Allgemein |
| `max_parallel_backups` | 10 | gleichzeitige Backups | Allgemein |
| `bandwidth_kbps` | 0 | Bandbreite je System in KB/s, 0 = unbegrenzt | Allgemein |
| `backup_retries` | 1 | Automatische Backup-Wiederholungen, 0 bis 3 (0 = aus) | Allgemein |
| `job_stall_minutes` | 30 | laufender Auftrag gilt als fehlgeschlagen, wenn sich der Rechner so lange nicht meldet; 0 = nie | Allgemein |
| `keep_jobs_days` | 180 | abgeschlossene Aufträge samt Protokoll löschen; 0 = nie. Wiederherstellungen bleiben so lange wie das Audit-Protokoll | Allgemein |
| `keep_audit_days` | 730 | Audit-Protokoll und Protokoll der Wiederherstellungen löschen; 0 = nie | Allgemein |
| `monitor_token` | leer | Token für `GET /api/monitor` (mindestens 16 Zeichen); leer = Endpunkt aus | Benachrichtigungen |
| `skip_offline_days` | 30 | Zeitplan überspringt Rechner, die so lange offline sind (nur bei Ziel „alle“ oder Gruppe); 0 = nie | Allgemein |
| `queue_expire_hours` | 24 | nicht abgeholtes geplantes Backup gilt danach als fehlgeschlagen, außer bei [Laptops](#laptops); 0 = nie | Allgemein |
| `session_idle_minutes` | 30 | Abmeldung ohne Eingabe; 0 = erst nach zwölf Stunden | Allgemein |
| `delete_approval` | 1 | Löschen von Hand braucht eine [zweite Person](#löschschutz) | Freigaben |
| `lock_days` | 0 | Sperrfrist neuer Backups in Tagen; 0 = aus | Freigaben |
| `ad_*` | leer | [Anmeldung mit Active Directory](#anmeldung-mit-active-directory) | Benutzer |
| `ldap_fingerprints` | leer | vertraute Zertifikate von Domänencontrollern (SHA-256, durch Leerzeichen getrennt) | Benutzer |
| `ldap_insecure` | 0 | 1 = AD-Suche ohne Zertifikatsprüfung; gilt nicht für die Anmeldung |  |
| `auto_update_agents` | 0 | 1 = nach einem Server-Update erhalten alle Agents die neue Version | Updates und Wartung |
| `gc_time` | 03:30 | tägliche Bereinigung (nicht mehr benötigte Chunks löschen) | Updates und Wartung |
| `verify_time` | 04:30 | Beginn der nächtlichen Prüfung | Updates und Wartung |
| `verify_until` | 07:00 | Ende der nächtlichen Prüfung | Updates und Wartung |
| `check_days` | 90 | in so vielen Tagen wird jeder Block einmal gelesen, 0 = aus | Updates und Wartung |
| `rollout_retry_minutes` | 15 | Abstand der Wiederholungen bei der Verteilung | Allgemein |
| `rollout_retry_hours` | 24 | Zeitraum der Wiederholungen, 0 = keine | Allgemein |
| `notify_*`, `smtp_*` | – | E-Mail-Benachrichtigung | Benachrichtigungen |
| `notify_stale_days` | 3 | Warnung bei Rechnern ohne Backup | Benachrichtigungen |
| `laptop_days` | 14 | Frist für [Laptops](#laptops) | Benachrichtigungen |
| `pxe_*` | aus | PXE-Dienste | Rettungssysteme |
| Server-Backup | 02:15 | [Passphrase und Uhrzeit](#einrichten-1) | Updates und Wartung |

### Uhrzeit

Unter **Verwaltung → Allgemein → Uhrzeit** stehen Uhrzeit, Zeitzone und Abgleich des Servers. Ein Super-Administrator stellt dort ein:

- **Zeitzone:** Aufträge starten in dieser Zeit. Eine Änderung gilt sofort, ohne Neustart.
- **NTP-Server:** eigene Zeitserver, zum Beispiel der Domänencontroller. Der Server braucht dafür UDP 123 nach außen. Bastion fragt jeden beim Speichern ab und nennt die, die nicht antworten. Leer gilt die Vorgabe des Betriebssystems.
- **Datum und Uhrzeit von Hand:** nur bei ausgeschaltetem Abgleich. Auf den [Löschschutz](#löschschutz) hat die Uhrzeit keinen Einfluss.

Voraussetzung ist `systemd-timesyncd`, bei Debian und Ubuntu der Standard. Gleicht `chrony` oder `ntpd` ab, gehören die Zeitserver in dessen Einstellungen.

---

## 14. Kommandozeile (Referenz)

### bastion-server
```
bastion-server [-data DIR] [-listen :8443] [-http 127.0.0.1:8080] [-pxe]
bastion-server -install-service -data DIR [-listen :8443]
bastion-server restore -from <Datei|Ordner> [-data DIR] [-force]
bastion-server update -from <Release-Ordner> [-data DIR] [-exe PROGRAMM] [-no-restart] [-force]
bastion-server -version
```

### bastion-agent
```
bastion-agent install --server URL --token TOKEN [--fingerprint SHA256] [--force]
bastion-agent enroll  --server URL --token TOKEN [--fingerprint SHA256]   nur anmelden, kein Dienst
bastion-agent uninstall
bastion-agent run          im Vordergrund (Diagnose)
bastion-agent status
bastion-agent backup-file [--to ORDNER] [--path PFAD]...   ohne Server in eine Exportdatei sichern
bastion-agent check-file DATEI                             Exportdatei prüfen
bastion-agent rescue [--auto]
bastion-agent version
```

`backup-file` und `check-file` fragen das Passwort ab. Skripte übergeben es in der Umgebungsvariable `BASTION_FILE_PASSPHRASE`.

Agent-Dateien:

| | Windows | Linux |
|---|---|---|
| Programm | `C:\Program Files\Bastion\bastion-agent.exe` | `/opt/bastion/bastion-agent` |
| Konfiguration/Protokoll | `C:\ProgramData\Bastion\` (`agent.log`) | `/var/lib/bastion/` |
| Dienst | `BastionAgent` | `bastion-agent` (systemd) |

---

## 15. Netzwerk und Firewall

| Richtung | Port | Zweck |
|---|---|---|
| Clients → Server | TCP 8443 | Agents, Weboberfläche, Rettungssystem |
| Server → Clients | TCP 5986 (5985) | Verteilung per WinRM (nur bei Push) |
| Server → Clients | TCP 22 | Verteilung per SSH (nur bei Push) |
| Server → Clients | UDP 9 (Broadcast) | Wake-on-LAN |
| Clients → Server | UDP 67, 69, 4011, TCP 8080 | PXE (optional) |
| Server → DC | TCP 389/636 | AD-Suche und Anmeldung (optional) |

---

## 16. Sicherheit

- **Agents:** melden sich einmalig mit einem Token an, erhalten ein eigenes Geheimnis, prüfen das Server-Zertifikat per Fingerabdruck. Konfiguration nur für SYSTEM/Administratoren lesbar.
- **Updates:** mit Ed25519 signiert; der Agent prüft Signatur und Prüfsumme.
- **Rettungsumgebung:** einmaliges Token, 48 Stunden gültig, nur für ein Backup.
- **Repository:** AES-256-GCM je Chunk (Chunk-ID als Zusatzdaten), Manipulationen fallen beim Lesen auf.
- **Server-Backup:** scrypt-abgeleiteter Schlüssel + AES-256-GCM; Passwort verschlüsselt in der Datenbank (für das tägliche Backup).
- **Exportdatei:** scrypt-abgeleiteter Schlüssel + AES-256-GCM, eigener Zufallsschlüssel je Datei. Nur der Dateiname verrät Rechner und Zeitpunkt.
- **Weboberfläche:** Argon2id-Passwörter, Brute-Force-Schutz, CSRF-Schutz, Audit-Protokoll, [Rollen](#rollen) und [Löschschutz](#löschschutz).
- **Zugangsdaten für die Verteilung:** verschlüsselt mit `vault.key`.
- Empfehlung: Server nicht in der Domäne betreiben bzw. mit eigenem Admin-Konto, NAS-Freigabe nur für das Bastion-Konto beschreibbar.

---

## 17. Wartung und Updates

**Server aktualisieren**

Mit Debian-Paket geht es in der Weboberfläche. Dafür braucht man die Rolle Superadministrator:

1. `bastion-server_<Version>_amd64.deb` und `SHA256SUMS.txt` vom Release herunterladen
2. **Verwaltung → Updates und Wartung → Server-Update (.deb)**: Paket auswählen. Der Server nimmt nur ein vollständiges Paket von Bastion für seine Prozessorart an, das nicht älter als die laufende Version ist
3. Angezeigte Prüfsumme mit der in `SHA256SUMS.txt` vergleichen
4. **Server aktualisieren**. Solange ein Vorgang läuft, geht es nicht los

Der Server ist dabei kurz nicht erreichbar, danach lädt die Seite von selbst neu. Startet die neue Version nicht, kommen das alte Paket und der alte Stand von Datenbank, Schlüsseln und Zertifikat zurück. Den Grund zeigt dieselbe Seite. `/etc/default/bastion-server` bleibt erhalten. Beides liegt bis zum nächsten Update in `<data>/update`, lesbar nur für root. Ein Ersatz für das Server-Backup ist das nicht, denn es liegt auf demselben Laufwerk wie der Server. Protokoll auf dem Server: `journalctl -u bastion-server-update`.

Der erste Wechsel von 0.8.0+rc7 oder älter geht nur auf dem Server selbst: `sudo apt install ./bastion-server_<Version>_amd64.deb`. Dieser Weg funktioniert auch später noch, aber ohne den automatischen Rückweg.

Ohne Debian-Paket das Release-Archiv entpacken und als root ausführen:
```bash
bastion-server update -from <Ordner>
```
`update` erledigt alles in einem Schritt:

1. Agent-Pakete aller Plattformen nach `<data>\agents` (der Server bietet sie danach zum Update an)
2. Rettungsskripte und Dokumentation neben das Server-Programm
3. Server-Programm ersetzen; das alte bleibt als `bastion-server.old` daneben liegen (Rückweg)
4. Dienst neu starten und warten, bis er läuft

Programm und Datenverzeichnis liest der Befehl aus dem eingerichteten Dienst. Datenbank-Änderungen werden beim Start automatisch nachgezogen. Nach dem Start in einer neuen Version aktualisiert der Server die Agents, wenn `auto_update_agents` auf 1 steht (Standard aus).

`bastion-server update` lehnt eine Paket-Installation ab, weil dpkg sonst nichts von den geänderten Dateien weiß (`-force` überschreibt trotzdem).

**Agents von Hand aktualisieren:** **Verwaltung → Updates und Wartung → Veraltete jetzt aktualisieren** oder je System im Menü unter **Systeme**.

**Regelmäßig:**
- **Verwaltung → Zu erledigen** und auf der **Übersicht** die Belegung der Speicherziele ansehen
- Status des Server-Backups unter **Verwaltung → Updates und Wartung** ansehen
- Beschädigte Backups suchen: **Backups**, Filter **Beschädigt**
- Notfall-Wiederherstellung des Servers einmal im Jahr testen

---

## 18. Fehlerbehebung

| Symptom | Ursache / Lösung |
|---|---|
| Verteilung: „kein Zugriff auf ADMIN$“ | Remote-UAC, siehe [Kapitel 4](#4-agents-verteilen) |
| Verteilung: „erreicht 172.16.50.10:8443 nicht“ | Firewall auf dem Server (eingehend TCP 8443; Ubuntu: `sudo ufw allow 8443/tcp`) oder im Netz |
| Verteilung: „kann den Namen … nicht auflösen“ | Server-Adresse fehlt oder ist ein Name ohne DNS-Eintrag: unter **Verwaltung → Allgemein** die „Adresse für Agenten“ mit IP-Adresse oder DNS-Namen eintragen |
| Backup bleibt auf „geplant“ | Der Auftrag nennt den Grund: Rechner offline, Grenze „Gleichzeitige Backups“ erreicht, Bereinigung oder Verschieben läuft. Steht nichts da, holt der Agent nicht ab: `agent.log` lesen |
| Backup startet eine bzw. zwei Stunden zu spät | Server steht auf UTC; Zeitpläne laufen in Serverzeit. Zeitzone unter [Uhrzeit](#uhrzeit) einstellen |
| Einstellungen lassen sich nicht speichern | Die Meldung nennt das Feld. Leer = Standardwert; Uhrzeiten als HH:MM, Server-Adresse vollständig mit `https://` und Port |
| Verteilung bleibt auf „wartet“ | Rechner aus/nicht erreichbar; läuft automatisch weiter, „Erneut versuchen“ für sofort |
| Backup-Warnung „VSS-Writer nicht nutzbar“ | `vssadmin list writers` prüfen (Writer in Fehlerzustand → Dienst neu starten); Schattenkopie-Speicher prüfen (`vssadmin list shadowstorage`) |
| „es läuft bereits ein anderer Snapshot“ | anderes Backup-Programm gleichzeitig; Zeitplan verschieben |
| WinPE: keine IP-Adresse | Rettungssystem übernimmt die alte IP; sonst Menü „Netzwerk einstellen“. Keine Netzwerkkarte → Treiber fehlt (VM: e1000 statt virtio) |
| Image-Restore startet nicht in WinPE | Secure Boot / BitLocker-Abfrage am Rechner prüfen; Auftrag zeigt nach dem Neustart „Wiederherstellungsumgebung wurde nicht ausgeführt“ |
| Restore-Prüfung fehlgeschlagen: Datenblöcke fehlen | Speicherziel beschädigt oder Dateien gelöscht. **Gesamten Speicher prüfen** laufen lassen, neues Backup erstellen |
| Agent dauerhaft offline | Dienst `BastionAgent` läuft? `C:\ProgramData\Bastion\agent.log` lesen |
| Server startet nicht | `<data>\server.log` lesen |

**Diagnosedaten:** **Verwaltung → Updates und Wartung → Diagnosedaten herunterladen** packt die Protokolle des Servers und der verbundenen Agents, Einstellungen, Zustand der Systeme und fehlgeschlagene Vorgänge in eine ZIP-Datei. Das geht ohne Internet, die Datei lässt sich auf einem USB-Stick mitnehmen. Passwörter, Schlüssel und Inhalte von Backups sind nicht dabei. Benutzer heißen darin `Benutzer-1`, `Benutzer-2` und so weiter, in allen Dateien gleich, auch in E-Mail-Adressen und Pfaden wie `C:\Users\…`. Namen von Rechnern, VMs und Ordnern sowie IP-Adressen sind enthalten. Von Agents, die offline oder zu alt sind, fehlt das Protokoll, `agents/LIESMICH.txt` in der ZIP-Datei nennt sie.

Protokolle von Hand:
- Server: `<data>\server.log`
- Agent: `C:\ProgramData\Bastion\agent.log`
- Rettungssystem: Protokoll des Auftrags in der Weboberfläche

---

## 19. Grenzen

- **Abweichende Hardware:** Treiber werden nicht in das wiederhergestellte Windows injiziert (kein „Universal Restore“).
- **VSS:** Liegt auch nur eine Datenbank einer SQL-Server-Instanz teilweise auf einem Laufwerk, das nicht im Backup ist, macht SQL Server für alle nicht mit und das Backup warnt. Dann das Laufwerk mitsichern.
- **WinRE-Partition** wird nicht mitgesichert (`reagentc` nach dem Restore).
- **EFS-Dateien** und Dateien, die nur in der Cloud liegen (OneDrive), werden übersprungen; BitLocker-Volumes werden unverschlüsselt wiederhergestellt.
- **Linux:** keine erweiterten MBR-Partitionen, kein mdadm-RAID, kein LUKS und keine weiteren btrfs-Subvolumes wie `/home`. Was davon eingehängt ist, nennt das Backup als Warnung, bitte mit einem Datei-Backup sichern. Ein LVM über mehrere Platten kommt beim Zurückspielen auf eine.
- **Weboberfläche:** für Bildschirme ab etwa 1100 Pixel Breite. Eine Ansicht für Handys ist nicht geplant.
- **Speicherziele:** Ordner und eingehängte Freigaben; kein S3 / unveränderlicher Speicher.
- **Restore-Prüfung** prüft Daten und Startdateien, startet das System aber nicht. Das macht der [Starttest](#isolierter-vm-starttest).
- Der Server hält das Verzeichnis aller Chunks im Arbeitsspeicher (rund 100 Byte je Chunk, also etwa 1 GB je 10 TB Repository bei 1 MB mittlerer Chunk-Größe). Die SQLite-Datenbank genügt auch für viele Rechner: Mit 200 Rechnern und einem halben Jahr Verlauf antwortet jede Abfrage der Oberfläche in unter 0,1 Sekunden, mit 1000 meist in unter 0,5 Sekunden (gemessen mit gespielten Rechnern).

---

## 20. Überwachung von außen

`GET /api/monitor` liefert den Stand als JSON, für Checkmk, Nagios oder eigene Skripte. Einschalten unter **Verwaltung → Benachrichtigungen → Überwachung von außen**. Das Token erlaubt nur diese Abfrage.

```
curl -fsSk --pinnedpubkey 'sha256//…' -H "Authorization: Bearer monitor:<Token>" https://<server>:8443/api/monitor
```

| Feld | Bedeutung |
|---|---|
| `ok`, `problems` | Gesamtstand und Liste der Probleme im Klartext |
| `agents[]` | je Rechner: `online`, `last_backup`, `backup_age` (Sekunden, -1 = keins), `last_status`, `stale` |
| `storages[]` | je Speicherziel: `online`, `free`, `total`, `free_percent`, `used` |
| `failed_24h`, `running`, `damaged_backups` | fehlgeschlagene Backups der letzten 24 Stunden, laufende Aufträge, beschädigte Backups |
| `last_cleanup`, `last_server_backup` | Zeitpunkt der letzten Bereinigung und des letzten Server-Backups |

Als Problem gelten: Rechner ohne Backup oder mit zu altem Backup (`notify_stale_days`), letztes Backup fehlgeschlagen, Speicherziel nicht erreichbar oder unter 10 % frei, beschädigte Backups, Server-Backup nicht eingerichtet, fehlgeschlagen oder älter als drei Tage.
