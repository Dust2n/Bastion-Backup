# Bedienung und Umsetzung

[Zum Konzept](README.md) · [Weitere Abläufe und Datenbanken](ABLAEUFE.md) · [Gestaltung und Maße](GESTALTUNG.md) · [Prototyp](prototyp.html)

Dieses Dokument schlägt vor, wie sich die VM-Konsole schrittweise in das vorhandene Webfrontend einfügt. Die Bildschirmbilder zeigen die Gestaltung mit Beispieldaten. Maßgeblich für ausführbare Aktionen bleiben die Berechtigungen, die Sicherung und die vom Server gemeldeten Möglichkeiten des Zielhosts.

## 1. Maschinen finden und beurteilen

**Alle VMs** ist eine gespeicherte Sicht auf die Maschinenliste. **Hosts und VMs** gruppiert dieselben Gäste nach ihrem Quellhost. Der Bereich **Handlungsbedarf** auf der Übersicht bündelt Maschinen mit fehlenden, veralteten oder beschädigten Ständen und fehlgeschlagenen Läufen. Eine betroffene VM zählt einmal, auch wenn mehrere Gründe zutreffen. Ein Klick auf eine Plattform links begrenzt diese Sicht auf die Quelle.

| Eingabe | Reaktion |
| --- | --- |
| Zeile oder VM-Name öffnen | Vorschau für die eindeutige Kombination aus Host-ID und VM-ID laden. In der Demo hebt ein Zeilenklick die Sammelauswahl auf. |
| Checkbox markieren | Die Anzahl an **Sichern** ändert sich. Bei mehreren VMs schließt die Vorschau. Die VM-Wiederherstellung steht erst bei einer eindeutigen Einzelwahl zur Verfügung. |
| Checkbox im Tabellenkopf | Nur die VMs der sichtbaren Ergebnismenge auswählen. Bei serverseitiger Seitennavigation den Umfang ausdrücklich angeben. |
| Suchen oder filtern | Trefferzahl sofort anpassen, Sammelauswahl zurücksetzen. Verschwindet die aktive VM, die Vorschau schließen oder eindeutig auf die neue Auswahl umstellen. |
| Sortieren | Nach Zeitstempel, Zahl oder Text sortieren. Den Zweitschlüssel aus der Maschinenidentität bilden. Die Vorschau folgt der VM bei einem Positionswechsel. |
| Zurück oder Schließen | Suchbegriff, Plattformfilter, Sortierung, offene Hostgruppen und Scrollposition wiederherstellen. |

Im Prototyp sucht **/** nach VM oder Host. In Bastion bleibt die globale Suche verfügbar. Die lokale Filterung erhält eine sichtbare Bezeichnung für ihren Geltungsbereich. Die bestehende Detailadresse einer VM bleibt als direkter Einstieg erhalten.

### Drei getrennte Aussagen zum Zustand

1. **Wie aktuell ist die Sicherung?** Die vorhandene Funktion [backupState](../../internal/server/web/js/fleet.js) prüft in dieser Reihenfolge Prüffehler, fehlenden Stand, Altersgrenze und aktuellen Stand. Die Zeit und der Schwellwert kommen vom Server. Das Wort **Überfällig** im Entwurf entspricht **Veraltet** im Bestand. Bei der Übernahme eine gemeinsame Bezeichnung für Übersicht und Liste verwenden.
2. **Was geschah beim letzten Lauf?** Ein fehlgeschlagener Lauf kann einen älteren brauchbaren Stand hinterlassen. Bei `sql-01` bleibt dafür das Datum in der letzten Spalte stehen. Nur einen eindeutig zugeordneten VM-Auftrag auswerten. Ein Fehler auf Hostebene darf nicht pauschal alle Gäste rot markieren.
3. **Ist der Host erreichbar?** Online, offline, laufender Auftrag und vom Host verschwundener Gast sind eigene Hinweise. Vorhandene Stände bleiben auch nach Verlust des Quellhosts auffindbar. Die Verfügbarkeit des Zielhosts separat prüfen.

Bei wenig Platz nennt die Zeile das dringendste Problem. Vorgeschlagene Reihenfolge ist **Prüffehler**, **Ohne Backup**, **Fehlgeschlagen**, **Veraltet**, **Aktuell**. Die Vorschau nennt alle Gründe und unterscheidet den letzten erfolgreichen Lauf von einer nachgewiesenen Prüfung. Ein unbekannter Zustand heißt **Unbekannt**.

Für den Verlauf die Tagesgrenzen des Servers und die Zuordnung zum einzelnen Gast verwenden. Die aggregierte Kalenderansicht des [Dashboards](../../internal/server/web/js/dashboard.js) reicht als Beleg für einzelne VM-Tage nicht aus. Falls diese Zuordnung fehlt, zuerst die Liste ohne Tagesstriche liefern. Als spätere Erweiterung bietet sich eine gebündelte Abfrage für alle sichtbaren VM-IDs und 14 Tage an.

## 2. Drei Plattformen gemeinsam sichern

[![Im Auftragsmonitor lassen sich Quelle, Ziel und Protokoll eines Laufs vergleichen.](ansichten/05-auftragsmonitor.png)](ansichten/05-auftragsmonitor.png)

Im Prototyp löst **Sichern (3)** drei simulierte Aufträge an `NAS-01` aus. Die reale Oberfläche muss die Art der Sicherung kenntlich machen.

1. Vor dem Start die ausgewählten Gäste nach Host aufschlüsseln. Bei Bedarf zwischen einmaliger Auswahl und vorhandenem Plan unterscheiden. Für jeden Auftrag den tatsächlich geltenden Speicherort anzeigen, soweit dieser bekannt ist.
2. Für eine einmalige VM-Auswahl die Namen der markierten Gäste pro Host an `POST /api/agents/{id}/backup` als `vms` senden. Der aktuelle Handler setzt dabei `plan_id` auf null. Die Aufbewahrung eines Plans gilt für diese Auswahl nicht. Die Oberfläche zeigt vor dem Start einen entsprechenden Hinweis.
3. Für einen Plan den vorhandenen Weg mit `plan_id` und gegebenenfalls `guest_plan` verwenden. Den erfassten Umfang vorab anzeigen. Ein Plan kann mehr Gäste enthalten als die aktuelle Auswahl. Eine mehrfach markierte identische Plan-Ausführung darf nur einmal in die Warteschlange gelangen.
4. Jede zurückgegebene `job_id` direkt verlinken. Bei einem Teilfehler etwa **2 von 3 Aufträgen angenommen** und den betroffenen Host mit Ursache anzeigen. Nur abgelehnte Teilaufträge erneut anbieten. Bei unklarer Antwort zuerst den Auftragsverlauf abgleichen.

**NAS-01** ist ein gemeinsames Beispielziel. Erst wenn die tatsächlichen Speicherorte übereinstimmen, darf die Zusammenfassung einen einzigen Namen nennen.

## 3. Eine VM auf einer anderen Plattform wiederherstellen

[![Die ausgewählte VM erp-01 kommt von VMware ESXi und erhält auf Proxmox VE einen eigenen Namen.](ansichten/11-vm-restore.png)](ansichten/11-vm-restore.png)

### Auswahl

1. **Quelle festhalten.** Im Kopf stehen `erp-01`, VMware ESXi und `esx-01`. Unter **Sicherungen** den gewünschten Stand auswählen. Die Oberfläche zeigt Uhrzeit, Speicherort und Prüfstatus, sofern bekannt. Intern die Snapshot-ID und den zugehörigen Schlüssel des VM-Volumes aufbewahren. Gleichnamige VMs auf anderen Hosts sind eigenständige Objekte.
2. **Ziel unabhängig laden.** Unter **Als neue VM** die vom Server gemeldeten Ziele nach Plattform und Host anzeigen. Der Plattformfilter der Liste hat hier keine Wirkung. Bei Wechsel des Zielhosts alle abhängigen Felder neu laden. Ungültig gewordene Speicher-, Pfad- und Netzwerte verwerfen.
3. **Kopie einrichten.** Im Beispiel sind das `pve-02`, `local-lvm` und `erp-01-restore`. Das endgültige Gastnetz bleibt getrennt. Die Kopie erhält neue MAC-Adressen. Betriebsrelevante Hinweise zu Treibern, BitLocker, vTPM und doppelter Gastidentität aus dem vorhandenen Ablauf weiter anzeigen, wenn sie zutreffen.
4. **Prüfen.** Die Zusammenfassung stellt Quelle, Stand und Speicherort dem Zielhost, neuem Namen, Zielmedium, Plattenbedarf, Netzwerk und Startverhalten gegenüber. Zurück erhält die Eingaben. Bei einem Wechsel von Quelle oder Stand verfällt eine frühere Prüfung.
5. **Ausführen.** Erst die bestätigte Zusammenfassung darf eine Anfrage senden. Währenddessen die Aktion sperren. Nach Annahme direkt den Auftrag öffnen. Ein angenommener Auftrag ist noch keine erfolgreich gestartete VM.

| Ziel | Sichtbare Eingaben und Prüfungen |
| --- | --- |
| Hyper-V | Zielhost und Pfad. Für einen Cluster einen aktiven Knoten und ein gemeldetes CSV auswählen. Pfad und CSV sind alternative Angaben. |
| Proxmox VE | Zielhost und gemeldeter Speicher. VM-ID optional im gültigen Bereich, Gasttyp nach Bedarf. Im Beispiel stehen 820 GB für 128 GB bereit. |
| VMware ESXi | **Erweiterung im Entwurf.** In der Simulation auswählbar. Im Produkt erst anbieten, wenn Server und Agent die Zielart, Speicher, Prüfungen und Ausführung unterstützen. Die vorhandene Proxy-Verbindung allein genügt dafür nicht. |

Eine Kapazitätsanzeige benötigt Werte für dasselbe Zielmedium mit vergleichbaren Einheiten. Die komprimierte Größe einer Sicherung ist kein Maß für den Platzbedarf der restaurierten Platten. Beispiel für die Fehlermeldung im Entwurf ist **480 GB erforderlich, 430 GB frei. Anderen Speicher wählen.** Fehlt eine belastbare Angabe, **Freier Platz unbekannt** anzeigen und die Entscheidung der tatsächlichen Zielprüfung überlassen.

### Andere Wiederherstellungsarten

- **Test**, **Als neue VM** und **Original ersetzen** bleiben getrennte Entscheidungen. Der Prototyp zeigt die Kopie. Testläufe bleiben isoliert. Beim Ersetzen gelten die bestehenden Warnungen und Schutzprüfungen für den jeweiligen Sicherungstyp.
- Für Systemabbilder kann das Rettungssystem vorübergehend ein eigenes Netz benötigen. Dieser Schritt ist vom endgültigen Gastnetz zu unterscheiden. Ein Direktimport, ein Boot-Test und eine VM-Wiederherstellung haben unterschiedliche Voraussetzungen.
- Die [Dateiwiederherstellung](ansichten/09-wiederherstellung.png) zeigt einen eigenen Dateibaum mit Zielordner und Konfliktregel. Für den gewählten Sicherungstyp nur tatsächlich verfügbare Verfahren zeigen.

## 4. Anschluss an das Projekt

Die HTML-Datei dokumentiert das gewünschte Verhalten mit statischen Daten. Für den Einbau die bestehenden Module und DOM-Helfer nutzen. Der Demo-Zustand bleibt außerhalb des Produktcodes.

| Bereich | Einstieg im Repository | Erster Änderungsschritt |
| --- | --- | --- |
| Navigation und Oberflächenfarben | [app.js](../../internal/server/web/js/app.js), [style.css](../../internal/server/web/style.css), [lib.js](../../internal/server/web/js/lib.js) | Rahmen und CSS-Variablen anpassen. Globale Suche, Theme-Einstellung, Rollen, Abmeldung und Aktualisierung erhalten. Komponenten mit den vorhandenen Helfern aufbauen. |
| Inventar | [fleet.js](../../internal/server/web/js/fleet.js), [pages-machines.js](../../internal/server/web/js/pages-machines.js) | `inventoryRows` und `pageAgents` als Ausgangspunkt nutzen. In `pageVM` VMware über Proxy ausdrücklich behandeln. Eine unbekannte Quelle als solche anzeigen. |
| Pläne, Aufträge und Sicherungen | [pages-backup.js](../../internal/server/web/js/pages-backup.js), [backups.js](../../internal/server/web/js/backups.js) | Dasselbe Tabellenraster verwenden. Vorhandene Filter, Protokolle und Links auf Einzelaufträge erhalten. |
| Wiederherstellung | [pages-machines.js](../../internal/server/web/js/pages-machines.js), [restores.js](../../internal/server/web/js/restores.js), [boot-tests.js](../../internal/server/web/js/boot-tests.js) | Die Felder und die Prüfung von `restoreVMDialog` und `restoreSteps` in der Vorschau wiederverwenden. Vorhandene Spezialfälle separat aufrufen. |
| Serverseitige Regeln | [api_admin.go](../../internal/server/api_admin.go), [vms.go](../../internal/server/vms.go), [restore_mode.go](../../internal/server/restore_mode.go) | Die Rollen und die Prüfungen in `startVMRestore` und `checkVMRestore` bleiben verbindlich. |

### Berechtigungen im aktuellen Server

| Vorgang | Route | Mindestrolle |
| --- | --- | --- |
| VM mit Ständen ansehen | `GET /api/agents/{id}/vms/{vm}` | viewer |
| Ziele laden | `GET /api/vm-targets` | viewer |
| Sicherung anfordern | `POST /api/agents/{id}/backup` | operator |
| Dateien wiederherstellen | `POST /api/snapshots/{id}/restore` | operator |
| VM wiederherstellen | `POST /api/snapshots/{id}/restore-vm` | admin |
| Plan speichern | `POST /api/plans` | admin |

Beim VM-Auftrag bezeichnet die ID im Pfad den Snapshot, `agent_id` im Auftrag den **Zielhost** und `volume` den zur Quelle gehörenden VM-Schlüssel. Für die Kopie gilt `restore_mode = new`. Die vorhandene Erfolgsmeldung mit `job_id` führt zu `#/jobs/{job_id}`. Die Oberfläche blendet nicht erlaubte Aktionen über die bestehende Rollenprüfung aus. Bei einer zwischenzeitlich geänderten Berechtigung die Serverantwort verständlich anzeigen.

### Leere, unvollständige und veraltete Daten

| Situation | Verhalten im Produkt |
| --- | --- |
| Erste Abfrage läuft | Tabellenkopf stehen lassen, „Maschinen werden geladen“ ankündigen. Noch keine Null als Anzahl zeigen. |
| Keine VMs oder keine Treffer | Neue Installation zum Einrichten eines Hosts führen. Bei aktiven Filtern **Filter zurücksetzen** anbieten. |
| Anfrage schlägt fehl | Letzte erfolgreiche Antwort mit Zeitstempel stehen lassen. Erneuten Abruf anbieten und ungeprüfte Aktionen sperren. |
| Neue Auswahl während des Ladens | Verspätete Antworten zur vorherigen VM verwerfen. Formulareingaben bei Hintergrundaktualisierung erhalten. |
| Kein Stand, kein erreichbares Ziel oder Ziel fällt aus | Ursache beim betroffenen Feld nennen. Auftrag blockieren, Ziele neu laden oder anderen Stand anbieten. |
| Name kollidiert oder Speicher reicht nicht | Eingaben erhalten, Fokus auf das fehlerhafte Feld setzen und die Korrektur benennen. |

## 5. Reihenfolge und Abnahme

**Erster Schritt** ist eine VM-Liste mit Vorschau auf Basis der bestehenden Daten und einem Einstieg in den bisherigen Wiederherstellungsdialog. **Danach** folgen die gemeinsame Tabellenkomponente für die übrigen Seiten, die Sammelauswahl und die Zielprüfung in der Vorschau. Tagesdaten pro VM, ESXi als direktes Ziel und die [Zeitpunktwiederherstellung von Datenbanken](ABLAEUFE.md) sind getrennte Erweiterungen mit eigenen Datenanforderungen.

| Prüffall | Erwartung |
| --- | --- |
| Zwei Hosts haben eine VM namens `erp-01` | Sortieren und Aktualisieren vertauschen weder Details noch Stände. |
| `sql-01` meldet einen Fehler, `test-01` besitzt keinen Stand | Beim ersten Gast bleibt der ältere Stand wählbar. Beim zweiten ist die Wiederherstellung gesperrt. |
| Je eine VM von drei Plattformen auswählen | Umfang und Speicherorte stimmen pro Host. Ein abgelehnter Auftrag dupliziert beim Wiederholen keinen angenommenen Auftrag. |
| `erp-01` auf `pve-02` kopieren | Die Prüfung zeigt den Stand, den neuen Namen, den Zielhost und das getrennte Netz. Abbrechen erzeugt keinen Auftrag. |
| Zielwechsel nach der Prüfung | Veraltete Zielwerte gelangen nicht in den Auftrag. Ein inzwischen offline gemeldetes Ziel blockiert die Bestätigung. |
| `files-01` mit 480 GB, in der Demo ESXi und `datastore-03` mit 430 GB wählen | Ein Speicherfehler verhindert die Freigabe. Ein größeres Ziel hebt die Sperre auf. |
| Jeweils als viewer, operator und admin anmelden | Anzeige und erlaubte Schreibaktionen entsprechen der Rollentabelle. Nur der Admin kann eine VM wiederherstellen. |
| 1440 × 850, 1280 × 720, 768 × 1024 und 390 × 844 prüfen | Lange Namen, leerer Verlauf, Tastaturbedienung und beide Farbmodi prüfen. Die Abschlussaktion bleibt erreichbar. |

Die Prüffälle für Rollen, parallele Anfragen und echte Hosts gehören zur späteren Integration. Die [lokale Demo](prototyp.html) dient der Prüfung von Anordnung und Bedienweg. Für Plattformtests gelten die [Hinweise zur Wiederherstellung](../WIEDERHERSTELLUNG.md).
