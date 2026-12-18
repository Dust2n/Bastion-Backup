# Bedienwege vom Übersichtsbild bis zur Datenbankkopie

[Konzept und Ansichten](README.md) · [Gestaltung](GESTALTUNG.md) · [Technische Umsetzung](UMSETZUNG.md)

## Was muss ich heute tun?

Die **Übersicht** beginnt mit dem Verhältnis von aktuellen zu allen angebundenen VMs. Jeder Abschnitt im Balken öffnet die zugehörige VM. Darunter stehen die offenen Fälle, sortierbar nach ihrem Handlungsbedarf in einer späteren Umsetzung. Der Einstieg benennt die Ursache und bietet die nächste sinnvolle Aktion an.

| Fall | Nächster Schritt |
| --- | --- |
| `sql-01` meldet einen Schreibfehler | **Fehler ansehen** öffnet den Auftrag. Vor einem neuen Versuch den Speicherort prüfen. |
| `git-01` verpasste einen Termin | Die Erreichbarkeit des Hosts prüfen und **Jetzt sichern** wählen. |
| `test-01` hat keinen Stand und keinen Plan | **Plan erstellen** öffnet einen neuen Plan mit dieser VM als Vorauswahl. |

Die nächsten Sicherungen, der freie Speicher und die letzten Aufträge beantworten die anschließenden Fragen. **Aufträge** zeigt auch zurückliegende Versuche und die zugehörige Meldung. Der Filter für Fehler und ausgefallene Läufe spart die Suche in erfolgreichen Aufträgen. Die Wiederholung bleibt ein eigener Auftrag.

## Was passierte vor zehn Tagen?

[![Ein früherer Fehler bei app-01 ist ausgewählt. Die Details darunter erklären den Vorfall.](ansichten/19-fehler-verlauf.png)](ansichten/19-fehler-verlauf.png)

Die Spalten im **Verlauf** zeigen das Datum und den Wochentag. Je Zelle steht das Ergebnis des letzten Sicherungsversuchs dieses Tages in UTC. Haken, Kreuz, Uhr und Strich stehen für Erfolg, Fehler, ausgefallenen Termin und fehlenden Plan. Die Legende bleibt oberhalb der Tabelle. **Stand heute** ganz rechts beschreibt den aktuellen Sicherungsstatus der VM.

Im Beispiel scheiterte `app-01` am 8. Dezember beim Schreiben auf `NAS-01`. Der ausgewählte Tag zeigt den Fehler. Der aktuelle Stand stammt vom 18. Dezember um 00:04 Uhr. Ein älterer erfolgreicher Eintrag ist nur dann wiederherstellbar, wenn der dazugehörige Sicherungspunkt noch vorhanden ist. Im Produkt müssen zusätzliche Fälle wie ein geplanter Ruhetag oder fehlende Telemetrie unterscheidbar bleiben.

## Vom Host zur Kopie

Unter **Hosts und VMs → hv-01 → app-01** zeigt die Vorschau den neuesten Stand, die zugeordneten Pläne, den nächsten Lauf, die Aufbewahrung und das letzte Ergebnis. Unter **Sicherungen** lässt sich ein älterer Stand auswählen. Eine offene Prüfung bedeutet, dass der Nachweis noch fehlt. Der übertragene Datenumfang eines Laufs kann wesentlich kleiner sein als die benötigte Zielplatte.

Die gewählte Sicherung bleibt bei der Zielwahl oben sichtbar. Eine neue Hostauswahl aktualisiert die verfügbaren Speicher. Erst danach erhält die neue VM ihren Namen. **Auftrag prüfen** zeigt den Vergleich der beiden Maschinen. Für die Trennung von Sicherungspunkt und Ziel dient der [Wiederherstellungsablauf von Veeam](https://helpcenter.veeam.com/docs/vbr/userguide/full_restore_mode_vm.html) als fachliche Orientierung.

**Dateien retten** öffnet dagegen ein schreibgeschütztes Datei-Backup von `files-01`. Ordner und Dateiliste gehören zu diesem festen Stand. Die Zielangaben betreffen ausschließlich die neue Kopie. Die [Projektbeschreibung](../../README.md) dokumentiert die Sicherung und Wiederherstellung einzelner Dateien. Die Simulation zeigt einen Ausschnitt davon. Ein VM-Snapshot allein rechtfertigt keine Zusage, beliebige Gastdateien durchsuchen zu können.

## Einen Backup-Plan anlegen oder ändern

1. **Backup-Pläne → Neuer Plan** öffnet die Konfiguration. Links stehen Name, Speicherort, Wiederholung, Startzeit in UTC und die nächste Ausführung. Rechts stehen die verfügbaren VMs. Alle Angaben gelten für denselben Plan.
2. Unter **Aufbewahrung je VM** bezeichnet **Letzte Sicherungen** eine Anzahl von Läufen. Die drei weiteren Felder geben an, wie viele Tages-, Wochen- und Monatsstände erhalten bleiben sollen. Null schaltet eine Regel aus. Ein Punkt kann mehrere Regeln erfüllen. Die vier Zahlen dürfen deshalb nicht zur Anzahl der Sicherungen addiert werden.
3. Eine oder mehrere VMs auswählen. Die Demo prüft auf leere Auswahl, doppelte Namen und vollständig deaktivierte Aufbewahrung. Die Werte sind Vorschläge zur Erprobung. Das Produkt muss den tatsächlich geltenden Zeitplan und die serverseitigen Regeln anzeigen.
4. **Plan erstellen** kehrt zur Planliste zurück. Ein Klick auf eine zugeordnete VM blendet die wichtigsten Gastangaben im Plan ein. **Bearbeiten** öffnet die belegten Felder wieder. **Abbrechen** verwirft den Entwurf. **Jetzt ausführen** zeigt die simulierten Aufträge.

Die Integration muss auch bestehende Cron-Ausdrücke, Ausnahmen, Gruppen und automatische Zuordnungen erhalten. Ein einfacher Editor darf unbekannte Planwerte nicht überschreiben. Beim Wechsel des Speicherorts die bestehende Auswahl zur Übernahme alter Sicherungen beibehalten.

## Plattformen, Speicher und Einstellungen

**Plattformen → Host hinzufügen** trennt den Hosttyp von der Einrichtung. Hyper-V und Proxmox VE benötigen im bestehenden Produkt einen Agenten. Für ESXi erfolgt der Zugriff über einen Proxy. Die Simulation nimmt einen Hostnamen auf und zeigt **Inventar ausstehend**. Sie fragt keine Zugangsdaten ab.

**Einstellungen** erlaubt die Wahl der Darstellung, des Einstiegs und der angebundenen Beispielumgebungen. Nur Proxmox VE aktiviert zu lassen, ist ein schneller Test für eine Einzelplattform. Die Navigation, die VM-Liste und die verfügbaren Ziele folgen dieser Auswahl. Im Produkt ergeben sich die Plattformen aus den gemeldeten Hosts. Historische Sicherungen abgemeldeter Quellen müssen über den Katalog weiter erreichbar bleiben. Das Abschalten einer Beispielumgebung ist keine Löschfunktion.

**Speicherorte → NAS-01** zeigt Kapazität, Pfad und zugeordnete Pläne. Ein neuer lokaler Ordner oder ein SMB-Ziel lässt sich als Beispiel anlegen und für einen neuen Plan vorauswählen. Die Demo prüft weder Zugriffsrechte noch die Erreichbarkeit. Bestehende Verwaltungsfunktionen für Agenten, Rollen, Zertifikate und Rettungssysteme bleiben bei einer Integration erhalten.

## Datenbanken zu einem bestimmten Zeitpunkt wiederherstellen

**Vorschlag für eine neue Funktion.** Die Oberfläche demonstriert eine einzelne Datenbank als gewünschtes Ergebnis. In Bastion wären dafür datenbankspezifische Sicherungen, Protokollarchivierung, Prüfungen und isolierte Zielsysteme erforderlich. Die Beispielzeitleiste ist unabhängig von den VM-Sicherungen.

[![Die Protokollkette von warehouse reicht nur bis 04:14:59 UTC.](ansichten/13-wal-luecke.png)](ansichten/13-wal-luecke.png)

| System | Was die Wiederherstellung benötigt | Wie die Kopie entsteht |
| --- | --- | --- |
| [Microsoft SQL Server](https://learn.microsoft.com/en-us/sql/t-sql/statements/restore-statements-arguments-transact-sql) | Geeignetes Wiederherstellungsmodell, passende Sicherung und zugehörige Transaktionsprotokolle | Datenbank unter neuem Namen auf die Zielinstanz zurückholen und die unterstützte Zeitgrenze mit `STOPAT` anwenden. |
| [PostgreSQL](https://www.postgresql.org/docs/current/continuous-archiving.html) | Basissicherung, passende Timeline und lückenlose WAL-Segmente | Den gesamten Cluster isoliert auf den Zielzeitpunkt bringen. Dann die benötigte Datenbank exportieren und als Kopie einlesen. |
| [MySQL](https://dev.mysql.com/doc/refman/26.10/en/point-in-time-recovery-binlog.html) | Konsistenter Ausgangsstand und zugehörige Binärprotokolle ab der protokollierten Startposition | Die Instanz isoliert bis zur geprüften Transaktionsgrenze wiederherstellen und das gewünschte Schema übernehmen. |
| [MariaDB](https://mariadb.com/docs/server/server-usage/backup-and-restore/mariadb-backup/point-in-time-recovery-pitr-mariadb-backup) | Vorbereitete Sicherung und dazu passende Binärprotokolle | Den Ausgangsstand in einer isolierten Instanz öffnen, die Binärprotokolle bis zum Ziel nachführen und das Schema separat exportieren. |

### Bedienung und Grenzen

1. Eine Datenbank auswählen. Das Fenster zeigt den Namen der Instanz, den Protokolltyp und das belegte Zeitfenster. Datum und Uhrzeit in UTC oder den Regler verwenden. Die Sekundeneingabe benennt den Wunschzeitpunkt. Die tatsächlich erreichbare Grenze hängt vom jeweiligen System und den vorliegenden Transaktionen ab.
2. Eine fehlende Protokolldatei unterbricht das erreichbare Fenster. Im Beispiel fehlt bei `warehouse` das WAL ab 04:15 Uhr. **Letzter erreichbarer Stand** springt auf 04:14:59 Uhr. Nur diese ausdrückliche Auswahl ändert den Zeitpunkt. Neu eintreffende Protokolle oder eine neue passende Basis können die Lage ändern.
3. Einen neuen Namen angeben. **Kopie prüfen** zeigt Zielzeit und Name. Die Simulation verwendet `recovery-lab` als isolierte Zielinstanz. Sie erzeugt erst nach Bestätigung einen Protokolleintrag. Ein Zurücksetzen der Produktivdatenbank ist in diesem Vorschlag ausgeschlossen.
4. Vor einer Umsetzung müssen unter anderem Versionskompatibilität, Protokollfolge, Schlüssel, freier Platz für die gesamte Zwischeninstanz, Abhängigkeiten über Datenbankgrenzen, Zugriffsrechte und die Bereinigung temporärer Kopien geklärt sein. Der Auftrag muss die tatsächlich erreichte Datenbankposition dokumentieren. Eine bloße Datumsangabe aus dem Browser reicht dafür nicht.

**Abnahme im Prototyp.** Für alle vier Systeme eine Kopie prüfen, nach der Prüfung die Uhrzeit ändern und die erneute Bestätigung kontrollieren. Für PostgreSQL den blockierten Zeitpunkt und die Rückkehr zum letzten verfügbaren Stand ausprobieren. Für den Produktivbetrieb sind separate Wiederherstellungstests mit echten Sicherungen jeder unterstützten Version erforderlich.
