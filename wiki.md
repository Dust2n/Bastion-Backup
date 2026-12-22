# Bastion Backup – Wiki

Handbuch für Betrieb, Administration und Notfall. Stand: Version 0.3.0.

**Inhalt**
1. [Überblick](#1-überblick)
2. [Architektur](#2-architektur)
3. [Installation des Servers](#3-installation-des-servers)
4. [Agents verteilen](#4-agents-verteilen)
5. [Speicherorte](#5-speicherorte)
6. [Backup-Pläne](#6-backup-pläne)
7. [Wie ein Backup abläuft](#7-wie-ein-backup-abläuft)
8. [Wiederherstellung](#8-wiederherstellung)
9. [Rettungssystem (WinPE / Linux / PXE)](#9-rettungssystem-winpe--linux--pxe)
10. [Restore-Prüfung](#10-restore-prüfung)
11. [Server-Sicherung und Notfall-Wiederherstellung des Servers](#11-server-sicherung-und-notfall-wiederherstellung-des-servers)
12. [Weboberfläche](#12-weboberfläche)
13. [Einstellungen (Referenz)](#13-einstellungen-referenz)
14. [Kommandozeile (Referenz)](#14-kommandozeile-referenz)
15. [Netzwerk und Firewall](#15-netzwerk-und-firewall)
16. [Sicherheit](#16-sicherheit)
17. [Wartung und Updates](#17-wartung-und-updates)
18. [Fehlerbehebung](#18-fehlerbehebung)
19. [Grenzen](#19-grenzen)
20. [Entwicklung](#20-entwicklung)

---

## 1. Überblick

Bastion ist eine selbst gehostete, zentral verwaltete Backup-Lösung für Windows- und Linux-Rechner.

| Funktion | Kurz |
|---|---|
| Zentrale Verwaltung | Weboberfläche für Rechner, Pläne, Speicherorte, Aufträge, Verteilung |
| Agent | ein Programm (~10 MB), Windows-Dienst bzw. systemd-Dienst, erscheint unter „Installierte Apps“ |
| Backups im laufenden Betrieb | Windows: VSS **mit Writern** (anwendungskonsistent), Linux: LVM/btrfs |
| Image-Backups | bootfähig, Wiederherstellung auch auf **kleinere** oder größere Festplatten |
| Image-Restore per Klick | Rechner startet selbst in WinPE/Linux im RAM, spielt das Image ein, startet neu |
| Datei-Restore | an den Originalort, anderswohin, oder Download im Browser |
| Agent-Verteilung | PowerShell, AD-Suche, IP-Scan, Push per SMB/WinRM/SSH, Vorab-Prüfung, automatische Wiederholung |
| Speicher | Deduplizierung, zstd, AES-256-GCM, mehrere Speicherorte (lokal, SMB) |
| Restore-Prüfung | liest Backups vollständig und prüft Startfähigkeit, auch automatisch |
| Server-Sicherung | Datenbank + Schlüssel verschlüsselt in jeden Speicherort, Wiederherstellung per Befehl |

---

## 2. Architektur

```
 Rechner (Agent) ──HTTPS, Zertifikat gepinnt──► Bastion-Server ──► Speicherort(e)
   Windows: VSS + BackupRead                     Weboberfläche, API      Chunks (dedupliziert,
   Linux:   LVM/btrfs-Snapshot                   Zeitplanung, Rollout    komprimiert, verschlüsselt)
                                                 SQLite-Datenbank        snapshots/*.json
                                                 PXE (optional)          server-backup/*.bsb
```

- **Verbindungsrichtung:** Die Agents bauen die Verbindung selbst auf (Long-Polling auf `/api/agent/poll`). Am Client muss **kein Port** geöffnet werden.
- **Datenformat:**
  - Dateien werden mit FastCDC in inhaltsabhängige Blöcke (Chunks) zerlegt.
  - Ein Chunk wird über seinen SHA-256 identifiziert, mit zstd komprimiert und mit AES-256-GCM verschlüsselt.
  - Gleiche Blöcke speichert ein Speicherort nur einmal, auch über alle Rechner hinweg.
- **Verzeichnisbaum:** Jedes Volume wird als JSONL-Baum mit allen Metadaten gespeichert, selbst wieder in Chunks.
- **Snapshot-Beschreibung:** Ein Backup ist eine JSON-Beschreibung (Rechner, Zeit, Partitionslayout, Volumes, Baum-Chunks). Sie liegt in der Datenbank **und** als Datei im Speicherort (`snapshots/<id>.json`).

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
| `bastion.db` | SQLite-Datenbank (Rechner, Pläne, Aufträge, Backups, Benutzer, Einstellungen) |
| `keys\repo.key` | **Schlüssel aller Backups** |
| `keys\signing.key` | Signaturschlüssel für Agent-Updates |
| `keys\vault.key` | Schlüssel für gespeicherte Zugangsdaten |
| `tls\cert.pem`, `tls\key.pem` | Server-Zertifikat (Agents pinnen den Fingerabdruck) |
| `repo\` | Standard-Speicherort |
| `agents\<os>-<arch>\` | Agent-Programme für Verteilung und Updates |
| `rescue\` | `winpe.wim`, `winpe-bcd`, `winpe-boot.sdi`, ISO, Linux-Kernel/initrd |
| `pxe\` | iPXE und wimboot |
| `snapshots\`, `cache\` | Kopien der Backup-Beschreibungen, Index für den Backup-Browser |
| `server.log` | Server-Protokoll |
| `initial-admin-password.txt` | Startpasswort des Benutzers `admin` |

---

## 3. Installation des Servers

### Bauen
Benötigt Go ≥ 1.26.11 (Go ab 1.21 lädt diese Version bei Bedarf selbst nach).
```powershell
.\build.ps1 -Version 0.3.0
.\build.ps1 -Version 0.3.0 -Publish C:\BastionData   # zusätzlich Agents für Verteilung/Updates bereitstellen
```
Ergebnis in `dist\<os>-<arch>\`: `bastion-server(.exe)`, `bastion-agent(.exe)`, `VERSION`.

### Einrichten
```powershell
# Windows (als Administrator)
.\bastion-server.exe -install-service -data C:\BastionData -listen :8443
```
```bash
# Linux
sudo ./bastion-server -install-service -data /var/lib/bastion-server -listen :8443
```

**Debian/Ubuntu: Paket** `bastion-server_<Version>_<amd64|arm64>.deb` aus dem Release (baut `release.ps1`, einzeln: `go run ./tools/mkdeb -version x.y.z -arch amd64`):
```bash
sudo apt install ./bastion-server_0.3.0_amd64.deb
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
- Für das Linux-Rettungssystem zusätzlich `debootstrap cpio zstd` (ISO: `grub-pc-bin grub-efi-amd64-bin xorriso mtools`) installieren.
- `sudo apt remove bastion-server` beendet den Dienst; das Datenverzeichnis bleibt auch bei `purge` erhalten.

Danach:
1. Weboberfläche öffnen: `https://<server>:8443`. Benutzer `admin`, Passwort aus `initial-admin-password.txt`, danach ändern.
2. **Einstellungen → Server-Adresse für Agents** eintragen (z. B. `https://backup01.firma.local:8443`).
3. **Einstellungen → Server-Sicherung:** Passwort festlegen (siehe [Kapitel 11](#11-server-sicherung-und-notfall-wiederherstellung-des-servers)). **Nicht überspringen.**
4. **Speicherorte** anlegen, mindestens einen auf einem anderen Gerät (NAS).
5. Rettungssysteme bauen ([Kapitel 9](#9-rettungssystem-winpe--linux--pxe)).
6. Agents verteilen und Pläne anlegen.

**Domänenzertifikat für die Weboberfläche**

1. Einen eigenen DNS-Namen wie `backup.firma.local` auf die Server-IP zeigen lassen. Für Agents und Rettungsmedien die bisherige Adresse beibehalten.
2. Ein Zertifikat für Serverauthentifizierung mit diesem DNS-Namen im SAN ausstellen lassen. Als PFX oder P12 mit privatem Schlüssel und Zwischenzertifikaten exportieren. Die Clients müssen der ausstellenden CA vertrauen.
3. Über eine geprüfte HTTPS-Verbindung am Bastion-Server als Administrator anmelden. Unter **Einstellungen → Webzertifikat** den Namen ohne Port eingeben, Datei auswählen (maximal 1 MiB) und Passwort eingeben. **Zertifikat prüfen** öffnet die Vorschau. Nach **Aktivieren** gilt es für neue Verbindungen zu diesem Namen, etwa `https://backup.firma.local:8443`.
4. Das Webzertifikat lässt sich dort ersetzen und entfernen. Bastion speichert den privaten Schlüssel verschlüsselt in der Datenbank. Das Importpasswort wird verworfen. Bei TLS-Terminierung an einem Reverse Proxy verwaltet der Proxy das sichtbare Zertifikat.

Das Standardzertifikat in `tls/cert.pem` und `tls/key.pem` bleibt für die IP und andere Namen aktiv. Bereits verteilte Agents prüfen dessen Fingerabdruck.

**Reverse-Proxy:** zusätzlich `-http 127.0.0.1:8080` starten und den Proxy darauf zeigen lassen.

---

## 4. Agents verteilen

Einzelne Systeme fügst du als Administrator unter **Systeme → System hinzufügen** hinzu, mehrere auf einmal unter **Verwaltung → Agent-Verteilung**.

### Eine Windows-Maschine per PowerShell hinzufügen

1. Im Reiter **PowerShell** bei Bedarf **Gruppe und Backup-Plan** öffnen und die Zuordnung wählen.
2. **Befehl erstellen** und anschließend **Befehl kopieren** wählen. Falls der Browser die Zwischenablage blockiert, den markierten Befehl mit Strg+C kopieren.
3. Auf der neuen Windows-Maschine (x64) PowerShell **als Administrator** starten. Den Befehl einfügen und Enter drücken.
4. Bastion bestätigt die Registrierung auf der geöffneten Seite. Unter **Maschinen** prüfen, ob der Agent online ist.

Die Maschine muss die angezeigte HTTPS-Adresse erreichen. Der Befehl verwendet `curl.exe` mit `--pinnedpubkey`, prüft zusätzlich die SHA-256-Prüfsumme und installiert den Agent als Windows-Dienst.

Der Befehl enthält einen vertraulichen Einmalcode, der nach 24 Stunden abläuft. Er lässt sich nach dem Verlassen der Seite nicht erneut anzeigen. Unter **Verwaltung → Agent-Verteilung → Installationscodes** kannst du einen ungenutzten Code widerrufen und anschließend einen neuen erstellen.

### Zentral installieren
1. **Zugangsdaten** anlegen: Windows (Domänen-Admin oder lokaler Admin) bzw. Linux (SSH mit Passwort oder Schlüssel).
2. **Rechner finden:** Active Directory (Domänencontroller, optional OU als Basis-DN) oder IP-Bereich (bis /20).
   - Die AD-Suche meldet sich mit einem Domänenkonto an. Das Passwort geht nur über eine verschlüsselte Verbindung (StartTLS) an einen Domänencontroller, dessen Zertifikat geprüft ist: entweder kennt Windows bzw. das Betriebssystem des Servers die ausstellende CA, oder der SHA-256-Fingerabdruck des Zertifikats steht in den Einstellungen unter **„Server und Agents → Vertraute Zertifikate der Domänencontroller“**.
   - Ist das Zertifikat unbekannt, bricht die Suche ab, **ohne das Passwort zu senden**, und nennt den Fingerabdruck des vorgelegten Zertifikats. Diesen am Domänencontroller gegenprüfen (`certutil -store My` bzw. Zertifikat-Snap-In) und eintragen.
   - `ldap_insecure = 1` schaltet die Prüfung ab (verschlüsselt, aber ohne Echtheitsprüfung wie bis 0.3.2). Nicht empfohlen.
3. Rechner auswählen.
4. **„Vorab prüfen“** – zeigt je Rechner ✓/✗ für:
   - Namensauflösung, offene Ports (SMB 445, WinRM 5986/5985, SSH 22)
   - SMB: Anmeldung, ADMIN$-Zugriff, Dienststeuerung
   - WinRM: Anmeldung, Adminrechte, **Verbindung vom Rechner zum Server**
   - SSH: Anmeldung, Agent-Programm für die Architektur, sudo, Verbindung zum Server
   
   Danach lassen sich direkt nur die bereiten Rechner installieren.
5. **Alle installieren** oder nur die bereiten Maschinen installieren. Über **Direkt installieren** lässt sich die Vorabprüfung überspringen.

| Methode | Voraussetzung |
|---|---|
| SMB + Dienststeuerung | Server läuft unter Windows; Datei- und Druckerfreigabe auf dem Client |
| WinRM | HTTPS (5986) mit einem Zertifikat, dem der Server vertraut. Über HTTP (`winrm quickconfig`, 5985) nur, wenn die Methode WinRM ausdrücklich gewählt ist: der Rechner lässt sich dann nicht prüfen und könnte die Anmeldung weiterreichen, deshalb kein Domänen-Admin-Konto verwenden |
| SSH | root oder sudo; bei Schlüsseln `NOPASSWD` |

**Remote-UAC:** Lokale Administratorkonten (außer dem eingebauten „Administrator“) haben über das Netz keine Adminrechte. Abhilfe: Domänenkonto verwenden oder auf dem Client einmalig:
```
reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System /v LocalAccountTokenFilterPolicy /t REG_DWORD /d 1 /f
```

### Status im Verlauf

| Status | Bedeutung |
|---|---|
| geplant / läuft | in Arbeit |
| **wartet** | Rechner war nicht erreichbar (aus, nicht im Netz). Neuer Versuch alle 15 Min. für 24 Std. (einstellbar). „Jetzt versuchen“ startet sofort. |
| fertig | Agent installiert und am Server angemeldet |
| fehlgeschlagen | Fehler, der einen Eingriff braucht (Passwort, Rechte, Firewall zum Server). Die Meldung nennt die Ursache. |

Schlägt die Anmeldung des Agents fehl, diagnostiziert der Installer selbst: DNS, TCP-Verbindung zum Server, TLS/Proxy, Zertifikats-Fingerabdruck.

### Manuell, GPO, Intune
Unter **Weitere Methoden** eine Bezeichnung, die Zahl der Verwendungen und die Gültigkeit wählen. **Installationscode erstellen** zeigt den Code und Befehle für Linux, Windows, GPO und Intune. Für eine vorhandene Agent-Datei unter Windows sieht der Befehl beispielsweise so aus.
```
bastion-agent.exe install --server https://backup01:8443 --token XXXX-XXXX-XXXX --fingerprint <sha256>
```

### Deinstallation
- In der Weboberfläche **Maschinen → Maschine auswählen → Mehr → Agent deinstallieren** öffnen
- Am Rechner: **Einstellungen → Apps → Installierte Apps → Bastion Backup Agent → Deinstallieren** oder `bastion-agent uninstall`

Der Agent meldet sich dabei beim Server ab. Der Rechner erscheint dann als **„deinstalliert“** (Filter in der Rechnerliste), nimmt an keinen Plänen mehr teil, seine Backups bleiben erhalten. Wird der Agent erneut verteilt, ist der Rechner mit seiner Historie wieder aktiv.

---

## 5. Speicherorte

Seite **Speicherorte**.

- **Lokal:** Laufwerk/Ordner des Servers (Ordnerauswahl, freier Platz wird angezeigt)
- **SMB:** Netzwerkfreigabe (NAS) mit Benutzer und Passwort

Jeder Plan wählt seinen Speicherort. Deduplizierung gilt **je Speicherort**.

Inhalt eines Speicherorts:
```
<Speicherort>\
  packs\xx\*.pack       Packdateien: viele Chunks (verschlüsselt) je Datei, etwa 64 MB
  packs\xx\*.idx        Verzeichnis der Chunks eines Packs
  chunks\xx\xx\…        Chunks im Format bis 0.3.2 (eine Datei pro Chunk), siehe unten
  quarantine\           beschädigte Chunks aus der Integritätsprüfung
  snapshots\*.json      Beschreibungen der Backups
  server-backup\*.bsb   Server-Sicherungen (siehe Kapitel 11)
```

**Packdateien (ab 0.4.0).** Bis 0.3.2 lag jeder Chunk in einer eigenen Datei. Das bedeutete pro Chunk ein Anlegen, ein Schreiben auf die Platte und ein Umbenennen sowie Hunderttausende kleiner Dateien, was besonders auf Netzwerkfreigaben bremst. Jetzt werden Chunks an Packdateien angehängt:

- Welche Chunks vorhanden sind, beantwortet der Server aus dem Arbeitsspeicher (rund 100 Byte je Chunk) statt mit einer Dateiabfrage.
- Auf die Platte gezwungen wird, bevor ein Backup angenommen wird, und zusätzlich alle 30 Sekunden. Ein angenommenes Backup verweist nie auf Daten, die ein Stromausfall noch nehmen könnte.
- Ein Pack beschreibt sich selbst. Fehlt sein Verzeichnis (`.idx`) oder wurde der Server beim Schreiben unterbrochen, liest er das Pack beim Start Satz für Satz, prüft jeden Chunk und schneidet einen unvollständigen Rest ab.

**Umstieg von 0.3.2.** Es ist nichts zu tun: Vorhandene Einzeldateien werden weiter gelesen und zur Deduplizierung genutzt. Die tägliche Bereinigung übernimmt sie in Packs und löscht die Einzeldateien, jeweils erst nachdem die Kopie sicher auf der Platte liegt. Der zusätzliche Platzbedarf dabei liegt bei einem Pack. **Ein Zurück auf 0.3.2 ist danach nicht mehr möglich**, weil ältere Versionen Packs nicht lesen.

**Bereinigung mit Packs.** Ein Pack ohne benötigten Chunk wird gelöscht. Ein Pack, das zu mehr als 30 % aus nicht mehr benötigten Chunks besteht, wird umgepackt. Einzelne nicht mehr benötigte Chunks in einem sonst gebrauchten Pack bleiben bis dahin liegen; der freigegebene Platz kann deshalb etwas später erscheinen als früher.

**Verschieben:** Wird der Speicherort eines Plans geändert, bietet Bastion an, vorhandene Backups zu verschieben. Backups, die zu keinem Plan gehören (von Hand ohne Plan gestartet oder Plan gelöscht), folgen keinem Plan; sie lassen sich auf der Seite Speicherorte mit **„Backups ohne Plan hierher“** verschieben. Daten werden kopiert, im Ziel geprüft und erst dann umgestellt; den alten Platz gibt die nächste Bereinigung frei.

**Speicherort fehlt:** Ist eine Freigabe oder Platte nicht eingehängt, schreibt Bastion nichts in den leeren Ordner. Backups dorthin schlagen mit einer Meldung fehl und laufen weiter, sobald die Daten wieder da sind. Sind sie verloren, die Backups dieses Speicherorts löschen; danach legt Bastion ihn neu an.

**Empfehlung:** Mindestens einen Speicherort auf einem **anderen Gerät** als dem Server betreiben.

---

## 6. Backup-Pläne

Unter **Backup-Pläne** nach Plan, Maschine oder Speicherort suchen. Mit **Neuer Plan** einen Plan erstellen.

1. Für ganze PCs, Server und Hyper-V-VMs **Image** wählen. Eine VM kann mit anderen Maschinen im selben Plan stehen. Den Host selbst nur auswählen, wenn auch sein eigenes Image gesichert werden soll. Es enthält seine Volumes mit Laufwerksbuchstaben, nicht den gemeinsamen Cluster-Speicher (CSV).
2. Unter **Maschinen auswählen** nach Name, IP-Adresse oder Host suchen und nach Typ und Gruppe filtern. Bei gleichnamigen VMs auf den angezeigten Host achten.
3. **Alle Treffer wählen** übernimmt die aktuellen Treffer über alle Seiten hinweg. Mit **Nur Auswahl** die gewählten Ziele prüfen. Vorher die Suchfilter leeren, um alle gewählten Ziele zu sehen.
4. Über **Gruppen und neue Maschinen automatisch einschließen** bei Bedarf eine Regel ergänzen. Gruppen und alle Agents erfassen Maschinen mit installiertem Agent. Für alle aktuellen und künftigen VMs eines Hosts die entsprechende VM-Regel wählen.
5. Zeitplan, Speicherort und Aufbewahrung festlegen und speichern.

Bastion fasst die ausgewählten VMs je Hyper-V-Host in einem Auftrag zusammen. Ein zusätzlich gewähltes Host-Image erhält einen eigenen Auftrag mit getrennter Aufbewahrung. Die VM-Sicherung verwendet weiterhin Hyper-V-Checkpoints. Ältere Pläne mit dynamischer Namensauswahl behalten ihre Host- und Namensregeln.

| Feld | Hinweis |
|---|---|
| Art | **Image** für PCs, Server und Hyper-V-VMs oder **Dateien und Ordner** für Maschinen mit eigenem Agent |
| Zeitplan | Voreinstellung oder Cron (`0 22 * * *` = täglich 22:00) |
| Aufbewahrung | letzte / tägliche / wöchentliche / monatliche |
| Speicherort | Ziel der Backups |
| Bandbreite | KB/s je Rechner, 0 = unbegrenzt |
| Ausschlüsse | Muster; bei Images werden Auslagerungsdatei, Ruhezustand, Temp, Update-Cache automatisch ausgelassen. Beim Backup-Server selbst kommen die lokalen Speicherorte und der Index-Cache automatisch dazu |
| Snapshot | für Datei-Backups abschaltbar; Images immer mit Snapshot |
| Ziele | Einzelne Maschinen, Gruppen, alle Agents oder alle VMs eines Hosts |

- Ist ein Rechner zur Backup-Zeit aus, versucht der Server **Wake-on-LAN**; sonst läuft das Backup, sobald er online ist.
- „Gleichzeitige Backups“ (Einstellungen) begrenzt die Last auf dem Server.
- Ein einzelnes Backup lässt sich jederzeit über „Jetzt sichern“ starten; mit „Behalten“ wird ein Backup von der Aufbewahrung ausgenommen.

---

## 7. Wie ein Backup abläuft

1. Der Server teilt dem Agent den Auftrag beim nächsten Poll mit (inkl. vorherigem Backup als Basis).
2. **Snapshot**
   - **Windows:** VSS-Requester mit Writern, Backup-Typ *COPY*.
     - SQL Server, Exchange, Hyper-V, Active Directory usw. schreiben ihre Daten vor dem Snapshot konsistent weg → **anwendungskonsistent**.
     - *COPY* kürzt keine Transaktionsprotokolle; andere Backup-Programme (z. B. SQL-Log-Sicherungen) bleiben unbeeinflusst.
     - Das Auftragsprotokoll zeigt „VSS-Snapshot mit Writern (anwendungskonsistent)“.
     - Sind die Writer nicht nutzbar, fällt Bastion auf einen Snapshot ohne Writer zurück und schreibt eine **Warnung** (Datenbanken dann nur absturzkonsistent).
   - **Linux:** LVM- oder btrfs-Snapshot; ohne beides läuft das Backup ohne Snapshot mit Warnung.
3. **Lesen:** Unveränderte Dateien (Größe und Zeitstempel gleich) werden aus dem vorherigen Backup übernommen, ohne sie zu lesen. Nur geänderte Dateien werden gelesen und in Chunks zerlegt.
4. **Übertragen:** Der Agent fragt, welche Chunks dem Speicherort fehlen, und lädt nur diese hoch.
5. **Abschluss:** Snapshot-Beschreibung an den Server, Index für den Backup-Browser wird erzeugt, Snapshot wird freigegeben.

---

## 8. Wiederherstellung

### Dateien und Ordner
Backup öffnen → Dateien auswählen → **„Auswahl wiederherstellen“**.
- Ziel: Originalort oder anderer Ordner, auch auf einem anderen Rechner.
- Verknüpfungen, die im Ziel schon liegen, werden nicht durchschrieben. Die betroffenen Dateien stehen als Fehler im Protokoll.
- In einem anderen Ordner entfallen unter Linux SUID-/SGID-Rechte, Gerätedateien und Sicherheitsattribute (`security.*`), und der Zielordner behält seine eigenen Rechte.
- Geöffnete Dateien ersetzt Bastion beim nächsten Neustart.
- Einzelne Dateien und Ordner (als ZIP) lassen sich direkt herunterladen.
- Suche über das ganze Backup: `rechnung`, `*.pdf`.

### Ganzes Daten-Volume
„Ganzes Volume wiederherstellen“ mit Option „vorher formatieren“: Das Volume wird im laufenden Betrieb ausgehängt, formatiert und zurückgespielt.

### Ganzes System (Image)
Rechner → Backup → **„Image wiederherstellen“**.

**Im laufenden Betrieb:**
1. Der Agent lädt WinPE, bindet Netzwerk- und Speichertreiber des Rechners ein und richtet einen **einmaligen** Start ein (Windows: BCD-Ramdisk + `bootsequence`, Linux: `grub-reboot`).
2. Der Agent speichert dabei die **aktuellen Netzwerkeinstellungen** (IP, Präfix, Gateway, DNS je Netzwerkkarte) im Auftrag.
3. Nach der Vorwarnzeit startet der Rechner neu in die Rettungsumgebung (läuft im RAM).
4. **Netzwerk in der Rettungsumgebung:**
   - Karten mit vorher fester IP bekommen diese sofort.
   - Sonst DHCP (bis 25 s), danach Rückfall auf die zuletzt bekannte Adresse.
   - Ist der Server trotzdem nicht erreichbar: Menü mit „Netzwerk einstellen“, „Erneut verbinden“, „Neustart in das bisherige System“. Die Festplatte ist bis dahin unverändert.
5. Partitionieren, Image einspielen, bootfähig machen, Neustart. Fortschritt live in der Weboberfläche.

**Mit USB-Stick, ISO oder PXE** (Rechner startet nicht mehr, neue Festplatte): siehe [Kapitel 9](#9-rettungssystem-winpe--linux--pxe).

**Andere Plattengröße:** Die Backup-Seite zeigt die Mindestgröße (belegte Daten + 10 % Reserve, mind. 1 GB, + Boot-Partitionen). Bei größeren Platten wächst die Systempartition mit. BIOS/MBR ↔ UEFI/GPT wird automatisch angepasst.

**Tipp:** Ist der Zielrechner ein Klon eines noch laufenden Systems, vor dem ersten Start das Netzwerk trennen (gleicher Name/IP).

---

### Exportdatei: Sicherung ohne Verbindung zum Server

Eine Exportdatei (`*.bastion`) enthält eine Sicherung vollständig und verschlüsselt. Sie hilft überall, wo Rechner und Bastion-Server nicht miteinander sprechen können, und eignet sich zum Weglegen, zum Beispiel auf Band.

| Aufgabe | So geht es |
|---|---|
| Sicherung in eine Datei schreiben | **Wiederherstellung** → Menü der Sicherung → „Exportieren“. Ziel ist der Browser-Download oder ein Ordner des Servers, etwa eine USB-Platte (nur Administratoren). Bei der Sicherung eines Hosts lässt sich eine einzelne VM wählen |
| System daraus wiederherstellen | Datei ins Hauptverzeichnis einer Platte oder in einen Ordner darin legen, Rechner vom [Rettungssystem](#bedienung) starten, „Von Datenträger wiederherstellen“. Netzwerk und Server sind nicht nötig |
| Rechner ohne Verbindung sichern | Agent-Programm auf eine USB-Platte kopieren und auf dem Rechner als Administrator bzw. root `bastion-agent backup-file --to E:\` ausführen. Eine Installation ist nicht nötig. Mit `--path` werden nur einzelne Ordner gesichert |
| Datei auf einen Server übernehmen | **Wiederherstellung** → „Datei importieren“, vom eigenen Computer oder von einem Pfad auf dem Server. Danach verhält sie sich wie jede andere Sicherung |
| Datei prüfen | `bastion-agent check-file DATEI` liest alles und vergleicht die Prüfsummen |

- **Das Passwort steht nirgends auf dem Server.** Ohne es ist die Datei wertlos. Mindestens 12 Zeichen.
- Die Datei enthält immer alles, was zur Sicherung gehört, auch bei einer Folgesicherung.
- FAT32 erlaubt nur Dateien bis 4 GB. USB-Platten mit NTFS oder exFAT formatieren.
- Eine unvollständig kopierte oder veränderte Datei wird abgelehnt. Während des Schreibens heißt sie `….teil`.
- Beim Import ordnet Bastion die Sicherung dem bekannten System zu. Kennt es das System nicht, legt es einen Eintrag ohne Agent an. Eine Sicherung, die schon vorhanden ist, wird nicht doppelt importiert.
- Rettungsmedien aus 0.6.0 und älter kennen den Menüpunkt noch nicht. Bitte neu bauen.
- USB-Platten gehören nie zur Sicherung des Systems, interne Platten schon.
- Dateisicherungen lassen sich nur über einen Server zurückholen, das Rettungssystem stellt ganze Systeme und VMs wieder her.

---

## 9. Rettungssystem (WinPE / Linux / PXE)

### Erstellen auf einem anderen PC (Server ohne Internet)

Der Bau braucht Internet (Windows ADK bzw. Debian-Paketquellen), der Bastion-Server nicht:

1. **Rettungssysteme** → „Build-Paket herunterladen“ (Windows oder Linux). Das Paket enthält das Bauskript, den aktuellen Agent und Adresse und Zertifikat-Fingerabdruck dieses Servers.
2. Auf einen PC mit Internet bringen. Er muss den Bastion-Server nicht erreichen. Entpacken und nach `LIESMICH.txt` bauen:
   - Windows (ADK + WinPE-Add-on): `bauen.cmd` als Administrator. Treiber (z. B. VirtIO, RAID/NVMe) vorher in den Ordner `treiber` legen.
   - Debian/Ubuntu: `sudo bash bauen.sh`
3. Das Ergebnis `bastion-rescue-winpe-upload.zip` bzw. `bastion-rescue-linux-upload.tar.gz` unter **Rettungssysteme** → „Rettungssystem hochladen“ auswählen.

Bastion prüft beim Hochladen, dass die Datei mit dem Build-Paket dieses Servers gebaut wurde (Zertifikat-Fingerabdruck) und dass die Dateien das richtige Format haben. Erst dann ersetzt es die vorhandenen Dateien. Die Seite zeigt, mit welcher Agent-Version das Rettungssystem gebaut wurde, und warnt, wenn ein neuerer Agent bereitsteht.

### Erstellen von Hand

| | Befehl | Ergebnis |
|---|---|---|
| Windows | `rescue\winpe\build.ps1 -Server … -Fingerprint … -Agent dist\windows-amd64\bastion-agent.exe -Out <data>\rescue` | `winpe.wim`, `winpe-bcd`, `winpe-boot.sdi`, `bastion-rescue-winpe.iso` |
| Linux | `sudo rescue/linux/build.sh --server … --fingerprint … --agent dist/linux-amd64/bastion-agent --out <data>/rescue` | Kernel, initrd, ISO |
| PXE | `rescue\pxe\fetch-ipxe.ps1 -Out <data>\pxe`, dann in den Einstellungen aktivieren | iPXE-Menü per proxyDHCP |

- WinPE braucht Windows ADK + WinPE-Add-on. Die Befehle mit eingesetzter Adresse und Fingerabdruck zeigt die Seite **Rettungssysteme**.
- **Nach jedem Agent-Update das WinPE neu bauen**, damit Rettungsprogramm und Agent zusammenpassen.
- **Bauen auf dem Server:** Ist auf dem (Windows-)Server das ADK mit WinPE-Add-on installiert, baut die Seite **Rettungssysteme** das WinPE per Knopf („Auf dem Server neu bauen“) als Auftrag mit Protokoll. Nach einem Server-Update geschieht das automatisch, wenn bereits ein WinPE vorhanden ist (Einstellung `auto_rescue_build`). Zusätzliche Treiber (z. B. VirtIO für virtuelle Maschinen) aus `<data>\rescue\drivers` werden eingebunden. Die vorhandenen Dateien werden erst nach einem vollständigen Bau ersetzt.
- Warnungen „Optionale WinPE-Pakete nicht hinzugefügt“ sind unkritisch.

### Bedienung
Vollbild-Oberfläche, Pfeiltasten, Enter, Esc. Tastatur Deutsch (umschaltbar auf US).

| Menüpunkt | Zweck |
|---|---|
| Von Datenträger wiederherstellen | [Exportdatei](#exportdatei-sicherung-ohne-verbindung-zum-server) von einer Platte dieses Rechners, ohne Netzwerk. Der Datenträger mit der Datei wird nicht als Ziel angeboten |
| Backup auswählen | als Bastion-Administrator anmelden, Rechner und Image wählen |
| Wiederherstellungs-Code | 8-stelligen Code aus der Weboberfläche (Image wiederherstellen → USB/ISO/PXE) eingeben |
| Netzwerk einstellen | DHCP oder statisch (IP/Präfix, Gateway, DNS) |
| Server-Adresse ändern | falls der Server umgezogen ist |
| Tastatur umschalten | DE ↔ US |
| Beenden | Eingabeaufforderung zur Diagnose (`wpeutil reboot` zum Neustart) |

Vor dem Start: Zusammenfassung mit neuem Partitionsplan und rote Sicherheitsabfrage („JA“).

---

## 10. Restore-Prüfung

Beantwortet die Frage „Lässt sich dieses Backup im Ernstfall wirklich zurückspielen?“, ohne etwas zu schreiben.

Ablauf (auf dem Server, als Auftrag „Restore-Prüfung“):
1. Alle Verzeichnisbäume werden gelesen.
2. **Jeder** Datenblock wird gelesen, entschlüsselt und gegen seine Prüfsumme geprüft.
3. Bei Image-Backups zusätzlich:
   - Datenträger-Layout vorhanden (nötig für leere Festplatten)
   - Windows: `Windows\System32\config\SYSTEM`, `ntoskrnl.exe`, `winload.efi`/`winload.exe`
   - Linux: `/etc/fstab`, Kernel `/boot/vmlinuz*`

Ergebnis:
- Badge **„geprüft“** bzw. **„Prüfung fehlgeschlagen“** in der Backup-Liste, Details auf der Backup-Seite
- bei Fehlern E-Mail-Benachrichtigung (wie bei fehlgeschlagenen Backups)

Starten:
- manuell: Backup öffnen → **„Wiederherstellbarkeit prüfen“**
- automatisch: täglich um `verify_time` (Standard 04:30) wird das **neueste Backup jedes Rechners** geprüft, wenn dessen letzte Prüfung älter als `verify_days` (Standard 7) ist. `verify_days = 0` schaltet das ab.

Dauer: etwa 1,5 Minuten für ein 13-GB-Image (abhängig von Speicherort und CPU). Es läuft immer nur eine Prüfung gleichzeitig.

Die tägliche **Integritätsprüfung** (Einstellung `scrub_time`) prüft dagegen alle Chunks eines Speicherorts, unabhängig von einzelnen Backups.

---

## 11. Server-Sicherung und Notfall-Wiederherstellung des Servers

### Warum
Die Backups sind mit `keys\repo.key` verschlüsselt. Geht der Server verloren (Hardwaredefekt, Ransomware) und mit ihm Schlüssel und Datenbank, sind **alle Backups wertlos** – auch die auf dem NAS.

### Was gesichert wird
Eine Datei `bastion-server-JJJJMMTT-hhmmss.bsb` mit:
- Datenbank (konsistente Kopie im laufenden Betrieb)
- `repo.key`, `signing.key`, `vault.key`
- TLS-Zertifikat und -Schlüssel (damit die Agents dem neuen Server vertrauen)

Die Datei ist mit einem **eigenen Passwort** verschlüsselt (scrypt + AES-256-GCM).

### Einrichten
**Einstellungen → Server-Sicherung**:
1. Passwort festlegen (mind. 12 Zeichen). **Getrennt vom Server aufbewahren** (Passwort-Safe, Tresor). Ohne dieses Passwort ist die Sicherung nutzlos.
2. Uhrzeit wählen (Standard 02:15).
3. „Jetzt sichern“ für eine erste Sicherung.

Danach wird täglich in **jeden** Speicherort unter `server-backup\` geschrieben; die letzten 14 bleiben erhalten. Die Statuszeile warnt, wenn alle Kopien nur auf dem Server selbst liegen. „Herunterladen“ liefert eine aktuelle Sicherung zum Ablegen an einem weiteren Ort.

### Notfall: Server neu aufbauen
1. Neuen Server installieren, möglichst mit **derselben IP-Adresse bzw. demselben DNS-Namen**.
2. Speicherorte erreichbar machen (NAS-Freigabe, Laufwerke unter denselben Pfaden/Laufwerksbuchstaben).
3. `bastion-server.exe` kopieren und als Administrator ausführen:
   ```powershell
   bastion-server.exe restore -from "\\NAS\Backups\Bastion" -data C:\BastionData
   ```
   - `-from`: Ordner eines Speicherorts (die neueste Sicherung wird gewählt) oder eine `.bsb`-Datei
   - Passwort wird abgefragt (oder Umgebungsvariable `BASTION_RESTORE_PASSPHRASE`)
   - `-force`: vorhandene Daten überschreiben (alte Dateien werden in `*.before-restore-*` umbenannt)
   - Bei SMB-Freigaben vorher ggf. `net use \\NAS\Backups /user:…` ausführen
4. Dienst einrichten:
   ```powershell
   bastion-server.exe -install-service -data C:\BastionData
   ```
5. Beim ersten Start übernimmt der Server automatisch alle Backups, die **nach** der Server-Sicherung entstanden sind (aus `snapshots\*.json` der Speicherorte, nur wenn alle Datenblöcke vorhanden sind).
6. Agent-Programme bereitstellen (`build.ps1 -Publish`) und WinPE neu bauen.

Die Agents verbinden sich von selbst wieder, sobald der Server unter der alten Adresse erreichbar ist (gleicher Zertifikats-Fingerabdruck).

### Testen
Den Ablauf regelmäßig auf einer Test-VM durchspielen: `restore` in ein leeres Datenverzeichnis, Server starten (ggf. mit anderem `-listen`-Port), Backups im Browser öffnen.

---

## 12. Weboberfläche

| Seite | Inhalt |
|---|---|
| Übersicht | Offene Punkte, Cluster und Nodes mit Zustand, Speicherbelegung, Sicherungen der letzten 30 Tage |
| Systeme | Nach Cluster gruppiert, VMs ausklappbar, Schnellfilter (offline, Sicherung überfällig, Update verfügbar), System hinzufügen, Details |
| Sicherungen | Aufträge anlegen, ändern und starten, Zeitplan |
| Wiederherstellung | Sicherungsstände, durchgeführte Wiederherstellungen, Tests, Acronis-Import |
| Aktivitäten | Laufende Vorgänge, Verlauf mit Protokoll, Abbrechen und Wiederholen |
| Speicher | Speicherziele, Belegung |
| Verwaltung | Allgemein, Auslastung, Benutzer, Freigaben, Protokolle, Benachrichtigungen, Netzwerk, Zertifikate, Updates und Wartung, Agent-Verteilung, Rettungssysteme (Build-Paket, Upload, PXE) |

**Umbau der Oberfläche (ab 0.6.0):** Andere Kapitel nennen teilweise noch Menüpunkte der alten Oberfläche, zum Beispiel „Maschinen“ (jetzt „Systeme“) oder „Einstellungen“ (jetzt „Verwaltung“). Neu installierte und geklonte Systeme meldet ein Hinweis über der Liste unter **Systeme**; dort lässt sich der Verlauf des bisherigen Eintrags übernehmen.

**Aufbau im Quellcode:** Die Oberfläche liegt in `webui` (React, TypeScript). `internal/server/web` ist der fertige Build daraus und wird mit jedem Build ganz ersetzt. Die Seiten Tests, Acronis-Import, Agent-Verteilung und Rettungssysteme sowie die Hinweise zu Klonen liegen als einfache Module in `internal/server/webext`. Der Server bindet sie beim Ausliefern der Startseite ein, ein neuer Build ändert daran nichts.

- Live-Aktualisierung über Server-Sent Events, kein Neuladen nötig.
- Hell/dunkel umschaltbar.

### Rollen

| Rolle | Darf |
|---|---|
| Auditor | alles ansehen, nichts ändern |
| Backup-Operator | sichern, prüfen, Dateien wiederherstellen |
| Restore-Operator | Dateien, Systeme und VMs wiederherstellen, Sicherungen prüfen und exportieren |
| Administrator | alles außer den Punkten der nächsten Zeile |
| Superadministrator | zusätzlich Administratoren anlegen und entfernen, Active Directory, Löschschutz, Abmeldezeit |

- Das erste Konto ist Superadministrator. Beim Update auf diese Version werden vorhandene Administratoren einmalig zu Superadministratoren. **Achtung:** Ältere Versionen kennen diese Rolle nicht. Vor einem Schritt zurück eine Server-Sicherung von vor dem Update bereithalten.
- Ein lokaler Superadministrator bleibt immer bestehen, damit die Anmeldung auch ohne Domäne klappt.
- Ohne Eingabe endet die Sitzung nach 30 Minuten (`session_idle_minutes`). Die automatische Aktualisierung der Seite zählt nicht als Eingabe.

### Anmeldung mit Active Directory

**Verwaltung › Benutzer › Active Directory:** Domäne, Domänencontroller und je Rolle eine Gruppe eintragen, speichern und mit einem Konto testen.

- Anmelden geht mit `name`, `name@domäne` oder `DOMÄNE\name`. Ein lokales Konto gleichen Namens hat Vorrang.
- Verschachtelte Gruppen zählen mit, die primäre Gruppe eines Kontos (meist „Domänen-Benutzer“) nicht. Wer in mehreren Gruppen ist, erhält die höchste Rolle.
- Die Verbindung ist immer verschlüsselt: LDAPS (636), sonst StartTLS (389). Der Domänencontroller braucht dafür ein Zertifikat. Vertraut ihm der Server nicht, nennt die Testmeldung den Fingerabdruck. Diesen am Domänencontroller vergleichen und dann unter „Vertraute Zertifikate“ eintragen.
- Bastion speichert kein Domänenpasswort. Die Rolle wird bei jeder Anmeldung neu bestimmt. Eine Änderung im AD wirkt also erst bei der nächsten Anmeldung. Soll jemand sofort draußen sein, das Konto unter **Benutzer** entfernen.

### Löschschutz

**Verwaltung › Freigaben › Löschschutz**

- **Freigabe durch eine zweite Person** (eingeschaltet): Wer eine Sicherung von Hand löscht, stellt einen Antrag. Ein anderer Administrator genehmigt ihn unter **Freigaben**. Den eigenen Antrag kann man nur zurückziehen. Auch das Abschalten braucht diese Freigabe. Dafür sind zwei Administratorkonten nötig. Ein lokales Konto, das jünger ist als der Antrag, darf nicht genehmigen.
- **Sperrfrist** (aus): Neue Sicherungen lassen sich so viele Tage nicht löschen, auch nicht mit Freigabe oder durch die Aufbewahrungsregel. Der Speicherbedarf steigt entsprechend. Eine spätere Änderung gilt nur für neue Sicherungen.
- Aufbewahrungsregeln löschen ohne Freigabe.
- Der Schutz gilt in Bastion. Wer Zugriff auf den Server selbst oder den Speicherort hat, kann Dateien weiterhin löschen.

---

### Dashboard lesen

- **Backup-Status** zeigt den neuesten vorhandenen Sicherungsstand pro Agent und pro gemeldeter VM. Eine VM-Sicherung zählt nur für die enthaltenen Gäste. „Aktuell“ beschreibt das Alter und ist keine Wiederherstellungsgarantie. Die Warnschwelle steht unter **Einstellungen → Benachrichtigungen**. „Prüffehler“ markiert beschädigte oder bei der Prüfung durchgefallene Sicherungen.
- **Erfolgsquote** zählt erfolgreiche Backup-Aufträge geteilt durch erfolgreiche und fehlgeschlagene Versuche in 30 Kalendertagen einschließlich heute. Wiederholungen zählen einzeln. Bei leerem Verlauf erscheint ein Strich.
- **Neue Daten** summiert die in den noch erfassten Backup-Metadaten angegebenen neuen Bytes pro Tag. Die Laufwerksbelegung erfasst dagegen auch Bereinigungen und fremde Dateien. Bastion misst beim Start und stündlich, behält den letzten Messwert je Tag und zeigt bis zu 30 Tage. Nach mindestens vier Messtagen über mindestens 72 Stunden schätzt Bastion die Restlaufzeit aus der durchschnittlichen Nettozunahme seit Messbeginn im Fenster. Nach Größenänderungen beginnt die Berechnung neu.
- **Geplante Backups** zeigt aktive automatische Pläne für heute ab jetzt und die folgenden sechs Tage in Serverzeit. Mehrere Starts pro Plan und Tag sind mit erstem und letztem Termin zusammengefasst.

### Wiederherstellungstest je Maschine

Unter **Wiederherstellung → Tests** wählen Administratoren System und Testart. Jede Testart hat einen eigenen Verlauf und Zeitplan. Die Datenprüfung liest die neueste Sicherung der gewählten Art vollständig und prüft die Prüfsummen auf dem Bastion-Server. Sie schreibt keine Dateien zurück und bestätigt keinen Systemstart. Bei Host-Sicherungen steht der Starttest am jeweiligen Gast zur Verfügung.

Für **Systemabbild starten** benötigt der Testhost zusätzlich ein Rettungsnetz mit DHCP und Zugriff auf Bastion sowie das passende Rettungsmedium. Nur während der Wiederherstellung hat das Rettungssystem Netzwerkzugriff. Vor dem Start des wiederhergestellten Systems entfernt der Agent das Rettungsmedium und alle Netzwerkkarten. Die Testkopie bekommt zwei CPUs und 2 GiB RAM für Linux oder 4 GiB für Windows.

### Isolierter VM-Starttest

Unter **Wiederherstellung → Tests** („VM starten“) können Administratoren die neueste Sicherung eines Gasts einmalig, täglich oder an einem Wochentag prüfen. Die Uhrzeit gilt in der angezeigten Serverzeitzone. Der Test folgt der VM-ID auch nach Umbenennungen.

1. Einen Online-Testhost mit aktualisiertem Agent auswählen. Für Proxmox zusätzlich den Plattenspeicher festlegen. Hyper-V verwendet den lokalen Standardpfad ohne Clusterrolle.
2. **Jetzt testen** oder **Zeitplan anlegen** wählen. Prüfen, ob genug Platz für den virtuellen Umfang der Testplatten und den Startspeicher der VM verfügbar ist. Der Agent verlangt jeweils 1 GiB Reserve.
3. Der Agent stellt die gesicherten Platten in einer neuen VM mit zufälligem Namen unter `btest-` ohne Netzwerkkarten wieder her. Nach dem Start wartet er höchstens fünf Minuten auf eine Antwort des QEMU-Gastagenten oder den Hyper-V-Heartbeat. Ein fehlender Gastdienst kann auch bei einem laufenden Betriebssystem zu einem negativen Ergebnis führen. Anwendungen und Netzwerkdienste werden dabei nicht geprüft.
4. Der Agent entfernt die Testkopie nach dem Versuch auch bei Abbruch oder Fehler. Nach einem Ausfall des Hosts oder des Agenten den im Protokoll genannten Namen und die Testplatten kontrollieren. Unter **Aktivitäten** stehen Status und Protokoll. Ein Test der neuesten Sicherung ersetzt keinen Backup-Zeitplan.

## 13. Einstellungen (Referenz)

**Aufträge wiederholen**

Unter **Aufträge → Fehlgeschlagen** können Operatoren und Administratoren ein fehlgeschlagenes Backup öffnen und mit **Backup wiederholen** erneut einplanen. Der Folgeauftrag hat eine eigene Nummer und verweist auf den ursprünglichen Auftrag. Planbasierte Backups verwenden die aktuellen Planeinstellungen. Einmalige VM-Backups behalten ihre VM-Auswahl.

Nach einem erkannten Verbindungsabbruch, einem Agent-Neustart während des Backups oder einem Agent-Zeitlimit wartet der erste automatische Versuch mindestens fünf Minuten. Bei weiteren Versuchen erhöht sich die Wartezeit auf zehn und dann fünfzehn Minuten. Die Anzahl ist unter **Einstellungen → Backups und Aufträge** einstellbar. Ein geplanter Versuch kann unter **Aktiv** abgebrochen werden. Für Wiederherstellungen, abgebrochene Backups und Aufträge mit bereits gespeichertem Snapshot gibt es keine automatische Wiederholung.

Die Detailansicht zeigt während der Übertragung bis zu 60 Durchsatzmessungen. Die Restzeit erscheint, sobald Datenrate und Gesamtgröße bekannt sind.

| Schlüssel | Standard | Bedeutung |
|---|---|---|
| `public_url` | automatisch | Adresse, unter der Agents den Server erreichen |
| `max_parallel_backups` | 10 | gleichzeitige Backups |
| `bandwidth_kbps` | 0 | Bandbreite je Rechner |
| `backup_retries` | 1 | Automatische Backup-Wiederholungen, 0 bis 3 (0 = aus) |
| `job_stall_minutes` | 30 | laufender Auftrag gilt als fehlgeschlagen, wenn sich der Rechner so lange nicht meldet; 0 = nie |
| `keep_jobs_days` | 180 | abgeschlossene Aufträge samt Protokoll löschen; 0 = nie |
| `keep_audit_days` | 730 | Audit-Protokoll löschen; 0 = nie |
| `monitor_token` | leer | Token für `GET /api/monitor` (mindestens 16 Zeichen); leer = Endpunkt aus |
| `skip_offline_days` | 30 | Zeitplan überspringt Rechner, die so lange offline sind (nur bei Ziel „alle“ oder Gruppe); 0 = nie |
| `queue_expire_hours` | 24 | nicht abgeholtes geplantes Backup gilt danach als fehlgeschlagen; 0 = nie |
| `session_idle_minutes` | 30 | Abmeldung ohne Eingabe; 0 = erst nach zwölf Stunden |
| `delete_approval` | 1 | Löschen von Hand braucht eine [zweite Person](#löschschutz) |
| `lock_days` | 0 | Sperrfrist neuer Sicherungen in Tagen; 0 = aus |
| `ad_*` | leer | [Anmeldung mit Active Directory](#anmeldung-mit-active-directory) |
| `ldap_fingerprints` | leer | vertraute Zertifikate von Domänencontrollern (SHA-256, durch Leerzeichen getrennt) |
| `ldap_insecure` | 0 | 1 = AD-Suche ohne Zertifikatsprüfung; gilt nicht für die Anmeldung |
| `auto_update_agents` | 0 | 1 = nach einem Server-Update erhalten alle Agents die neue Version |
| `auto_rescue_build` | 1 | nach einem Server-Update ein vorhandenes WinPE-Rettungssystem neu bauen; 0 = aus |
| `gc_time` | 03:30 | tägliche Bereinigung (nicht mehr benötigte Chunks löschen) |
| `scrub_time` | aus | tägliche Integritätsprüfung aller Chunks |
| `verify_time` | 04:30 | Uhrzeit der automatischen Restore-Prüfung |
| `verify_days` | 7 | Prüfabstand je Rechner, 0 = aus |
| `rollout_retry_minutes` | 15 | Abstand der Wiederholungen bei der Verteilung |
| `rollout_retry_hours` | 24 | Zeitraum der Wiederholungen, 0 = keine |
| `notify_*`, `smtp_*` | – | E-Mail-Benachrichtigung |
| `notify_stale_days` | 3 | Warnung bei Rechnern ohne Backup |
| `pxe_*` | aus | PXE-Dienste |
| Server-Sicherung | 02:15 | Passwort und Uhrzeit, eigene Karte in den Einstellungen |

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
| Server → Clients | TCP 445 | Verteilung per SMB (nur bei Push) |
| Server → Clients | TCP 5986 (5985) | Verteilung per WinRM (nur bei Push) |
| Server → Clients | TCP 22 | Verteilung per SSH (nur bei Push) |
| Server → Clients | UDP 9 (Broadcast) | Wake-on-LAN |
| Clients → Server | UDP 67, 69, 4011, TCP 8080 | PXE (optional) |
| Server → DC | TCP 389/636 | AD-Suche und Anmeldung (optional) |
| Server → NAS | TCP 445 | SMB-Speicherorte |

---

## 16. Sicherheit

- **Agents:** melden sich einmalig mit einem Token an, erhalten ein eigenes Geheimnis, prüfen das Server-Zertifikat per Fingerabdruck. Konfiguration nur für SYSTEM/Administratoren lesbar.
- **Updates:** mit Ed25519 signiert; der Agent prüft Signatur und Prüfsumme.
- **Rettungsumgebung:** einmaliges Token, 48 Stunden gültig, nur für ein Backup.
- **Repository:** AES-256-GCM je Chunk (Chunk-ID als Zusatzdaten), Manipulationen fallen beim Lesen auf.
- **Server-Sicherung:** scrypt-abgeleiteter Schlüssel + AES-256-GCM; Passwort verschlüsselt in der Datenbank (für die tägliche Sicherung).
- **Exportdatei:** scrypt-abgeleiteter Schlüssel + AES-256-GCM, eigener Zufallsschlüssel je Datei. Nur der Dateiname verrät Rechner und Zeitpunkt.
- **Weboberfläche:** Argon2id-Passwörter, Brute-Force-Schutz, CSRF-Schutz, Audit-Protokoll, [Rollen](#rollen) und [Löschschutz](#löschschutz).
- **Zugangsdaten für die Verteilung:** verschlüsselt mit `vault.key`.
- Empfehlung: Server nicht in der Domäne betreiben bzw. mit eigenem Admin-Konto, NAS-Freigabe nur für das Bastion-Konto beschreibbar.

---

## 17. Wartung und Updates

**Server aktualisieren**
```powershell
.\build.ps1 -Version x.y.z
.\dist\windows-amd64\bastion-server.exe update -from .\dist
```
`update` nimmt den Ordner aus `build.ps1` oder ein entpacktes Release-Archiv und erledigt alles in einem Schritt:

1. Agent-Pakete aller Plattformen nach `<data>\agents` (der Server bietet sie danach zum Update an)
2. Rettungsskripte und Dokumentation neben das Server-Programm
3. Server-Programm ersetzen; das alte bleibt als `bastion-server.exe.old` daneben liegen (Rückweg)
4. Dienst neu starten und warten, bis er läuft

Programm und Datenverzeichnis liest der Befehl aus dem eingerichteten Dienst. Datenbank-Änderungen werden beim Start automatisch nachgezogen. Nach dem Start in einer neuen Version

- baut der Server ein vorhandenes WinPE-Rettungssystem neu (Einstellung `auto_rescue_build`, Standard an),
- aktualisiert er die Agents, wenn `auto_update_agents` auf 1 steht (Standard aus).

**Server aus dem Debian-Paket:** einfach das neue Paket installieren (`sudo apt install ./bastion-server_x.y.z_amd64.deb`). Es stellt die neuen Agents bereit und startet den Dienst neu; `/etc/default/bastion-server` bleibt erhalten. `bastion-server update` lehnt eine Paket-Installation ab, weil dpkg sonst nichts von den geänderten Dateien weiß (`-force` überschreibt trotzdem).

**Agents von Hand aktualisieren:** Rechner → „Alle aktualisieren“ (oder je Rechner im ⋯-Menü).

**Regelmäßig:**
- Status der Server-Sicherung in den Einstellungen ansehen
- Badges der Restore-Prüfung in den Backup-Listen
- Belegung der Speicherorte (Übersicht)
- Notfall-Wiederherstellung des Servers einmal im Jahr testen

---

## 18. Fehlerbehebung

| Symptom | Ursache / Lösung |
|---|---|
| Verteilung: „kein Zugriff auf ADMIN$“ | Remote-UAC, siehe [Kapitel 4](#4-agents-verteilen) |
| Verteilung: „erreicht 172.16.50.10:8443 nicht“ | Firewall auf dem Server (eingehend TCP 8443; Ubuntu: `sudo ufw allow 8443/tcp`) oder im Netz |
| Verteilung: „kann den Namen … nicht auflösen“ | Server-Adresse fehlt oder ist ein Name ohne DNS-Eintrag: unter Einstellungen „Server-Adresse für Agents“ mit IP-Adresse oder DNS-Namen eintragen |
| Backup bleibt auf „geplant“ | Der Auftrag nennt den Grund: Rechner offline, Grenze „Gleichzeitige Backups“ erreicht, Bereinigung oder Verschieben läuft. Steht nichts da, holt der Agent nicht ab: `agent.log` lesen |
| Backup startet eine bzw. zwei Stunden zu spät | Server steht auf UTC; Zeitpläne laufen in Serverzeit. Linux: `sudo timedatectl set-timezone Europe/Berlin`, dann Dienst neu starten |
| Einstellungen lassen sich nicht speichern | Die Meldung nennt das Feld. Leer = Standardwert; Uhrzeiten als HH:MM, Server-Adresse vollständig mit `https://` und Port |
| Verteilung bleibt auf „wartet“ | Rechner aus/nicht erreichbar; läuft automatisch weiter, „Jetzt versuchen“ für sofort |
| Backup-Warnung „VSS-Writer nicht nutzbar“ | `vssadmin list writers` prüfen (Writer in Fehlerzustand → Dienst neu starten); Schattenkopie-Speicher prüfen (`vssadmin list shadowstorage`) |
| „es läuft bereits ein anderer Snapshot“ | anderes Backup-Programm gleichzeitig; Zeitplan verschieben |
| WinPE: keine IP-Adresse | Rettungssystem übernimmt die alte IP; sonst Menü „Netzwerk einstellen“. Keine Netzwerkkarte → Treiber fehlt (VM: e1000 statt virtio) |
| Image-Restore startet nicht in WinPE | Secure Boot / BitLocker-Abfrage am Rechner prüfen; Auftrag zeigt nach dem Neustart „Wiederherstellungsumgebung wurde nicht ausgeführt“ |
| Restore-Prüfung fehlgeschlagen: Datenblöcke fehlen | Speicherort beschädigt oder Dateien gelöscht; Integritätsprüfung laufen lassen, neues Backup erstellen |
| Agent dauerhaft offline | Dienst `BastionAgent` läuft? `C:\ProgramData\Bastion\agent.log` lesen |
| Server startet nicht | `<data>\server.log` lesen |

Protokolle:
- Server: `<data>\server.log`
- Agent: `C:\ProgramData\Bastion\agent.log`
- Rettungssystem: Protokoll des Auftrags in der Weboberfläche
- Verteilung per SMB: `C:\Windows\Temp\bastion-install.log` auf dem Client (wird nach Auswertung gelöscht)

---

## 19. Grenzen

- **Abweichende Hardware:** Treiber werden nicht in das wiederhergestellte Windows injiziert (kein „Universal Restore“).
- **VSS:** ein Snapshot je Volume; Datenbanken mit Daten und Logs auf verschiedenen Volumes sind je Volume konsistent, nicht volumeübergreifend.
- **WinRE-Partition** wird nicht mitgesichert (`reagentc` nach dem Restore).
- **EFS-Dateien** werden übersprungen; BitLocker-Volumes werden unverschlüsselt wiederhergestellt.
- **Linux:** keine erweiterten MBR-Partitionen, kein mdadm-RAID.
- **Speicherorte:** lokal und SMB; kein S3 / unveränderlicher Speicher.
- **Restore-Prüfung** prüft Daten und Startdateien, bootet das System aber nicht tatsächlich.
- Der Server hält das Verzeichnis aller Chunks im Arbeitsspeicher (rund 100 Byte je Chunk, also etwa 1 GB je 10 TB Repository bei 1 MB mittlerer Chunk-Größe). Sehr große Umgebungen (> 200 Rechner) brauchen außerdem eine externe Datenbank.

---

## 20. Entwicklung

```powershell
go test ./...
go vet ./...
```

| Verzeichnis | Inhalt |
|---|---|
| `cmd/bastion-server`, `cmd/bastion-agent` | Programme |
| `internal/chunker` | FastCDC |
| `internal/repo` | Chunk-Speicher, Snapshot- und Baumformat |
| `internal/layout` | Partitionslayout und Skalierung |
| `internal/fsx` | Dateisystem mit allen Metadaten |
| `internal/platform` | VSS (COM mit Writern), LVM, btrfs, Layout-Erfassung |
| `internal/transfer` | Upload mit Deduplizierung, paralleler Download |
| `internal/agent` | Agent-Dienst, Backup, Restore, Image-Staging, Netzwerkdaten |
| `internal/rescue` | Rettungsprogramm (TUI, Netzwerk, Partitionierung) |
| `internal/tui` | Vollbild-Textoberfläche |
| `internal/server` | API, Weboberfläche (`web`: Build, `webext`: Zusatzseiten), Zeitplanung, Rollout, Restore-Prüfung, Server-Sicherung, PXE |
| `rescue/` | Build-Skripte für WinPE, Linux, PXE |
| `webui/` | Quellcode der Weboberfläche, siehe `webui/README.md` |


## Überwachung von außen

`GET /api/monitor` liefert den Stand als JSON, für Checkmk, Nagios oder eigene Skripte. Der Endpunkt existiert nur, wenn in den Einstellungen ein Monitoring-Token (mindestens 16 Zeichen) gesetzt ist. Das Token erlaubt nur diese Abfrage.

```
curl -fsSk --pinnedpubkey 'sha256//…' -H "Authorization: Bearer monitor:<Token>" https://<server>:8443/api/monitor
```

| Feld | Bedeutung |
|---|---|
| `ok`, `problems` | Gesamtstand und Liste der Probleme im Klartext |
| `agents[]` | je Rechner: `online`, `last_backup`, `backup_age` (Sekunden, -1 = keins), `last_status`, `stale` |
| `storages[]` | je Speicherort: `online`, `free`, `total`, `free_percent`, `used` |
| `failed_24h`, `running`, `damaged_backups` | fehlgeschlagene Backups der letzten 24 Stunden, laufende Aufträge, beschädigte Backups |
| `last_cleanup`, `last_server_backup` | Zeitpunkt der letzten Bereinigung und Server-Sicherung |

Als Problem gelten: Rechner ohne Backup oder mit zu altem Backup (`notify_stale_days`), letztes Backup fehlgeschlagen, Speicherort nicht erreichbar oder unter 10 % frei, beschädigte Backups, Server-Sicherung nicht eingerichtet, fehlgeschlagen oder älter als drei Tage.
