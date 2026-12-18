# Bastion Backup – Designkonzept für die VM-Konsole

**Eine VM auswählen, den letzten brauchbaren Stand finden und den Zielhost unabhängig von der Quelle wählen.** Das ist der zentrale Ablauf dieser Konsole. Ein Beispiel aus der Abbildung ist `erp-01`. Die VM läuft auf VMware ESXi, ihre Sicherung liegt auf `NAS-01` und die neue Kopie soll auf Proxmox VE entstehen. Quelle, Stand und Ziel bleiben bis zur Prüfung gleichzeitig sichtbar.

[![Die ausgewählte VMware-VM erp-01 und der Zielhost pve-02 stehen nebeneinander in der VM-Konsole.](ansichten/11-vm-restore.png)](ansichten/11-vm-restore.png)

[Interaktiver Prototyp](prototyp.html) · [Abläufe und Datenbanken](ABLAEUFE.md) · [Gestaltung und Maße](GESTALTUNG.md) · [Bedienung, Schnittstellen und Abnahme](UMSETZUNG.md)

> **Entwurf mit Beispieldaten.** Der Prototyp läuft lokal. Er liest keine Infrastruktur aus und legt keine echten Sicherungen oder VMs an. Das Dokument beschreibt einen Vorschlag für die Oberfläche. Die ausgelieferte Webanwendung bleibt unverändert.

## In zwei Minuten ausprobieren

Auf GitHub [prototyp.html](prototyp.html) öffnen, über **Download raw file** speichern und die Datei im Browser öffnen. Aus einem lokalen Checkout genügt ein Doppelklick auf `docs/design/prototyp.html`. Alle Stile, Symbole und Beispieldaten stecken in der Datei. Ein Neuladen setzt die Simulation zurück.

1. **Eine VM auf einer anderen Plattform wiederherstellen.** Am Desktop ist `erp-01` ausgewählt. Im Reiter **Als neue VM** den Stand vom 18.12.2026 um 02:15 Uhr auf `NAS-01` und das Ziel **Proxmox VE / pve-02** prüfen. **Auftrag prüfen** zeigt die geplante Kopie mit getrenntem Netzwerk. **Auftrag simulieren** öffnet das zugehörige Protokoll.
2. **Drei Plattformen gemeinsam sichern.** Unter **Alle VMs** die Checkboxen von `erp-01`, `files-01` und `web-01` markieren. **Sichern (3)** erzeugt in der Demo drei getrennt nachvollziehbare Aufträge mit demselben Speicherort.
3. **Einen Fehler einordnen.** Unter **Übersicht → 3 Fälle öffnen** die Zeile `sql-01` öffnen. Der letzte Lauf ist fehlgeschlagen. Unter **Sicherungen** bleibt der vorherige Stand sichtbar. Bei `test-01` fehlt dagegen jeder Stand. Deshalb lässt sich dort keine Wiederherstellung starten.

4. **Eine Störung von letzter Woche finden.** Im **Verlauf** auf **Mit Fehlern** filtern und bei `app-01` den 8. Dezember öffnen. Die Tageszelle zeigt den damaligen Schreibfehler, **Stand heute** zeigt den inzwischen aktuellen Schutz.
5. **Einen Plan ändern.** Unter **Backup-Pläne** einen Plan und anschließend eine zugeordnete VM auswählen. Die VM-Angaben stehen unmittelbar unter der Tabelle. **Bearbeiten** öffnet die Auswahl neben Zeitplan, Ziel und Aufbewahrung. Beim Speichern bleibt der Plan ausgewählt.
6. **Eine Datenbank vor einem Fehler zurückholen.** Unter **Datenbanken** die PostgreSQL-Datenbank `warehouse` auswählen. Für 06:42:17 UTC fehlt ein Teil der WAL-Kette. **Letzter erreichbarer Stand** springt auf 04:14:59 UTC. Anschließend die isolierte Kopie prüfen und simulieren. Für den Produktivbetrieb wäre eine neue Datenbankintegration erforderlich.

## Was die Oberfläche leisten soll

- **Eine gemeinsame Liste.** Der Betrieb entscheidet, ob gerade alle VMs, nur offene Fälle oder die Gäste eines bestimmten Hosts interessieren. Der Plattformfilter links verändert die Liste. Er begrenzt keine Wiederherstellungsziele.
- **Eine Aufgabe pro Auswahl.** Die Zeile öffnet die Vorschau. Die Checkbox stellt eine Menge für gemeinsame Aktionen zusammen. Eine Wiederherstellung bezieht sich immer auf genau eine VM und einen Stand.
- **Ein kurzer Verlauf an der richtigen Stelle.** In der Spalte **7 Tage** fällt bei `app-02` der rote Strich vor dem letzten grünen auf. Heute ist die Sicherung wieder aktuell. Für die Frage, was gestern passiert ist, gibt es den 14-Tage-Verlauf und das Auftragsprotokoll.
- **Ein sicherer Einstieg.** Die neue VM erhält einen eigenen Namen und bleibt zunächst ausgeschaltet und ohne Netzwerk. Das Ersetzen des Originals ist ein eigener, ausdrücklich gewählter Ablauf.

## Direkte Wiederherstellung als neue VM

Die Quellplattform steht in der Zeile, das Ziel in der Spalte. Die Tabelle bezieht sich auf VM-Sicherungen. Ein Start über Rettungsmedien und die Wiederherstellung von Systemabbildern sind gesonderte Verfahren.

| Sicherung aus | Hyper-V | Proxmox VE | VMware ESXi |
| --- | --- | --- | --- |
| Hyper-V | vorgesehen | vorgesehen | Entwurf |
| Proxmox VE | vorgesehen | vorgesehen | Entwurf |
| VMware ESXi 7 über Proxy | vorgesehen | vorgesehen | Entwurf |

**Vorgesehen** bezeichnet einen im Projekt beschriebenen Zielweg. Ob er für eine bestimmte Sicherung verfügbar ist, hängt unter anderem vom Zielhost, dessen Ausstattung und dem Gastsystem ab. **Entwurf** bezeichnet die drei zusätzlichen Wege, die nur die Simulation anbietet. Ein ESXi-Host als Quelle ist noch kein direkter Zielhost. Die produktive Auswahl richtet sich nach den vom Server gemeldeten Zielen.

Siehe [Projektübersicht](../../README.md), [VMware über Proxy](../VMWARE.md), [Wiederherstellungswege und Labortests](../WIEDERHERSTELLUNG.md) und [Zielauswahl im Agent](../../internal/agent/vmrestore.go).

## Zwanzig Ansichten derselben Konsole

Alle Bilder entstanden aus dem beiliegenden Prototyp bei 1440 × 850 CSS-Pixeln. Ein Klick öffnet die große Ansicht. Für den direkten Einstieg im Browser den angegebenen Abschnitt an den lokalen Dateinamen anhängen, etwa `prototyp.html#hosts`. Der Einstieg für das große Bild oben ist `#restore`.

| Maschinen verwalten | Sicherungen vergleichen |
| --- | --- |
| **01 · Schnellansicht** · `#detail`<br>[![VM mit Status, Plattform und letztem Auftrag](ansichten/01-schnellansicht.png)](ansichten/01-schnellansicht.png)<br>Eine Zeile öffnet die Details im rechten Bereich. | **02 · Inventar** · `#list`<br>[![Breite Tabelle mit Quellhost, Gast und Sicherungsplan](ansichten/02-inventar.png)](ansichten/02-inventar.png)<br>Die geschlossene Vorschau gibt Platz für Gast, Host, Platte und Plan frei. |
| **03 · Handlungsbedarf** · `#issues`<br>[![Drei unterschiedliche Sicherungsprobleme](ansichten/03-arbeitsvorrat.png)](ansichten/03-arbeitsvorrat.png)<br>Fehlende, überfällige und fehlgeschlagene Sicherungen getrennt beurteilen. | **04 · Hosts und VMs** · `#hosts`<br>[![Virtuelle Maschinen gruppiert nach Host](ansichten/04-strukturbaum.png)](ansichten/04-strukturbaum.png)<br>Eine Hostgruppe aufklappen und die betroffenen Gäste sehen. |
| **05 · Aufträge** · `#jobs`<br>[![Der markierte Auftrag und sein Protokoll](ansichten/05-auftragsmonitor.png)](ansichten/05-auftragsmonitor.png)<br>Im unteren Bereich bleibt Platz für mehrzeilige Fehlermeldungen. | **06 · Dunkle Ansicht** · `#dark`<br>[![Dieselbe Liste im Dunkelmodus mit Sicherungsständen](ansichten/06-dunkelmodus.png)](ansichten/06-dunkelmodus.png)<br>Die Anordnung bleibt im Dunkelmodus gleich. |
| **07 · Backup-Pläne** · `#plans`<br>[![Plan mit zugeordneten VMs und nächsten Terminen](ansichten/07-planeditor.png)](ansichten/07-planeditor.png)<br>Die Auswahl einer zugeordneten VM bleibt im Plan. | **08 · Verlauf** · `#history`<br>[![Ergebnisse je VM und Kalendertag](ansichten/08-sicherungsverlauf.png)](ansichten/08-sicherungsverlauf.png)<br>Wiederkehrende Ausfälle über 14 Tage vergleichen. |
| **09 · Dateiwiederherstellung** · `#files`<br>[![Dateinamen, Änderungszeiten und Zielordner der Kopie](ansichten/09-wiederherstellung.png)](ansichten/09-wiederherstellung.png)<br>Vor der Kopie Dateigröße, Änderungsdatum und Konfliktverhalten kontrollieren. | **10 · Übersicht** · `#overview`<br>[![Verteilung der Sicherungsstände, offene Fälle und Aufträge](ansichten/10-betriebsuebersicht.png)](ansichten/10-betriebsuebersicht.png)<br>Von einer Anzahl in die zugehörige gefilterte Liste wechseln. |

### Weitere Abläufe

| Einrichtung und Betrieb | Wiederherstellung und Prüfung |
| --- | --- |
| **12 · Datenbanken** · `#databases`<br>[![Auswahl von Datenbank und Zielzeit](ansichten/12-datenbanken.png)](ansichten/12-datenbanken.png) | **13 · Fehlendes WAL** · `#gap`<br>[![Gesperrte Prüfung nach der Protokolllücke](ansichten/13-wal-luecke.png)](ansichten/13-wal-luecke.png) |
| **14 · Plattformen** · `#connections`<br>[![Quellhosts und mögliche Zielhosts](ansichten/14-plattformen.png)](ansichten/14-plattformen.png) | **15 · Speicherorte** · `#storagePage`<br>[![Speicherkapazität und Pläne](ansichten/15-speicherorte.png)](ansichten/15-speicherorte.png) |
| **16 · Einstellungen** · `#settings`<br>[![Angebundene Beispielumgebungen](ansichten/16-einstellungen.png)](ansichten/16-einstellungen.png) | **17 · Plan bearbeiten** · `#editor`<br>[![Aufbewahrung und Auswahl der VMs](ansichten/17-plan-bearbeiten.png)](ansichten/17-plan-bearbeiten.png) |
| **18 · Sicherungspunkte** · `#points`<br>[![Prüfstatus und übertragene Daten je Sicherung](ansichten/18-sicherungspunkte.png)](ansichten/18-sicherungspunkte.png) | **19 · Historischer Fehler** · `#incident`<br>[![Fehler an einem früheren Tag](ansichten/19-fehler-verlauf.png)](ansichten/19-fehler-verlauf.png) |
| **20 · Auftrag prüfen** · `#review`<br>[![Gegenüberstellung von Quelle und Kopie](ansichten/20-auftrag-pruefen.png)](ansichten/20-auftrag-pruefen.png) | **11 · Ziel wählen** · `#restore`<br>[![Zielhost und Kapazität vergleichen](ansichten/11-vm-restore.png)](ansichten/11-vm-restore.png) |

## Einstieg für die Umsetzung

Als ersten Schritt bietet sich die Maschinenliste mit aufklappbarer Vorschau an. Damit lassen sich die Navigation, die Tabellendichte und der Weg zur vorhandenen Wiederherstellung gemeinsam bewerten. Die [Gestaltung](GESTALTUNG.md) legt die wiederverwendbaren Komponenten fest. Die [Umsetzung](UMSETZUNG.md) ordnet sie dem bestehenden Code zu und enthält konkrete Prüffälle.

Das Bedienmuster mit einklappbarer Navigation, Tabellenwerkzeugen und angehefteter Vorschau orientiert sich am [Matrix42 New Look](https://docs.matrix42.com/1073669_new-look-overview/3409177_new-look-overview). Die VM-Auswahl, der Sicherungsverlauf und die Zielprüfung sind auf Bastion zugeschnitten.
