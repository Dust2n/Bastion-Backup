# Gestaltung der VM-Konsole

[Zum Konzept](README.md) · [Bedienung und technische Umsetzung](UMSETZUNG.md) · [HTML-Referenz](prototyp.html)

## Die Zeile als Ausgangspunkt

Ein Beispiel für den täglichen Rundgang ist `sql-01`. Der Operator sieht in einer Zeile den Namen, VMware ESXi, den fehlgeschlagenen Lauf und die Uhrzeit des letzten vorhandenen Stands. Ein Klick öffnet rechts die Details. Die benachbarten VMs bleiben zum Vergleich im Blick. Wer weiter zur nächsten VM geht, behält die Position in der Liste.

[![Die ausgewählte Zeile und ihre Details teilen sich die Arbeitsfläche.](ansichten/01-schnellansicht.png)](ansichten/01-schnellansicht.png)

Die Gestaltung folgt diesem Ablauf. Die Tabelle nimmt den verfügbaren Platz ein. Nur ein Wechsel des Arbeitsbereichs bekommt eine durchgehende Trennlinie. Die vier wiederkehrenden Erkennungsmerkmale sind das gefaltete B in der Kopfzeile, die blaue Auswahlkante, die sieben Tagesstriche und die rechts angeheftete Vorschau. Die Tagesstriche zeigen echte Unterschiede zwischen Maschinen und bleiben das markanteste Element in der Liste.

## Arbeitsfläche

Referenz ist ein Browserfenster mit **1440 × 850 CSS-Pixeln** bei 100 % Zoom. Die PNGs sind für scharfe Schrift mit Faktor 1,5 exportiert. Größen immer in der HTML-Datei messen.

| Bereich | Referenz | Verhalten |
| --- | --- | --- |
| Kopfzeile | 52 px hoch | Menü, Wortmarke, Pfad, Suche und Benutzerwerkzeuge bleiben erreichbar. |
| Navigation | 203 px breit | Die aktive Ansicht hat eine getönte Fläche. Anzahlen stehen rechts. Die Reihenfolge bleibt bei Filterwechseln stabil. |
| Werkzeugleiste | 49 px hoch | Links die Aktionen zur Auswahl, dann Filter. Rechts Trefferzahl, Export und Vorschau. |
| Liste | rund 776 px bei offener Vorschau | Die Überschriften bleiben beim Scrollen stehen. Das Tabellenende geht in eine ruhige Grundfläche über. |
| Vorschau | rund 461 px bei 1440 px Breite | VM-Details ab 1211 px über `clamp(404px, 32vw, 510px)`, darunter `clamp(355px, 30vw, 490px)`. Innen 18 px am Desktop. Inhalt separat scrollbar, Abschlussaktionen am unteren Rand. |
| Fußzeile | 27 px hoch | Verbindungszustand und Kontext. Im Prototyp stehen hier Simulation und Zurücksetzen. |

Die Vorschau beginnt unter der Werkzeugleiste, bündig mit dem Tabellenkopf. Beim Öffnen zuerst die zusätzlichen Spalten der breiten Liste ausblenden. Die linke Kante der VM-Namen bleibt stehen. Der aktive Reiter hat eine 2 px starke Linie. Ein Wechsel zu **Als neue VM** behält Name und Quellhost im Kopf.

## Tabellen als gemeinsamer Baustein

[![Breite Inventaransicht ohne Vorschau](ansichten/02-inventar.png)](ansichten/02-inventar.png)

- **Ein Raster.** Kopf 36 px, Datenzeile 37 px, Checkboxspalte 33 px. Namen linksbündig und etwas kräftiger, Mengen und Größen rechtsbündig, Zahlen mit gleich breiten Ziffern. Eine durchgehende Linie von 1 px trennt die Zeilen. Auch die letzte kurze Seite behält ihre Zeilenhöhe.
- **Feste Reihenfolge.** Auswahl, VM-Name, Plattform, Status, sieben Tage und letzter Sicherungsstand bilden den Kern. Die breite Ansicht ergänzt Host, Gast, Laufwerksgröße und Plan. Die Vorschau enthält die ausgeblendeten Details. Bei Platzmangel sollen zuerst die ergänzenden Angaben weichen.
- **Eindeutige Auswahl.** Eine geöffnete VM hat eine hellblaue Zeile und eine linke 3-px-Kante. Der Mauszeiger darf diese Auswahl nicht überdecken. Ein Häkchen kennzeichnet ausschließlich die Menge für eine Sammelaktion. Sortierung und Aktualisierung halten die Auswahl über die Maschinen-ID.
- **Lange Namen.** In der Liste auf eine Zeile kürzen. Im Detail den vollen Namen umbrechen und kopierbar lassen. Ein Tooltip allein reicht für Tastatur und Touch nicht aus. Fehlende Werte bekommen einen Strich, ein nachweislich fehlender Stand den Text **Noch nie**.
- **Wiederverwendung.** [Hosts](ansichten/04-strukturbaum.png) ergänzen eine aufklappbare Gruppenzeile. [Aufträge](ansichten/05-auftragsmonitor.png) öffnen das Protokoll unten, damit lange Meldungen Platz haben. Der [Verlauf](ansichten/08-sicherungsverlauf.png) ersetzt freie Spalten durch Kalendertage. Kopf, Auswahl und Schrifthierarchie bleiben gleich.

### Was die sieben Striche bedeuten

Von links nach rechts laufen die letzten sieben Kalendertage bis heute. Ein Strich misst 6 × 13 px, der Abstand 3 px. Der kurze waagerechte Strich ist 3 px hoch. Ein später erfolgreicher Lauf darf einen Fehler von gestern nicht aus der Zeitreihe entfernen. Das Beispiel `app-02` zeigt diesen Fall.

Für den Produktivbetrieb je Tag den letzten abgeschlossenen Lauf auswerten. Bei mehreren Läufen zusätzlich die Anzahl der Fehler im zugänglichen Tagesdetail nennen. Ein Tag ohne geplanten Lauf, ein ausgefallener Termin und fehlende Daten brauchen unterscheidbare Bezeichnungen. Die Demo zeigt dafür vereinfachte Beispieldaten. Ohne belegte Tageswerte die Spalte ausblenden. Der [14-Tage-Verlauf](ansichten/08-sicherungsverlauf.png) zeigt Einzelheiten mit Symbolen und Datum.

## Schrift, Symbole und Farbe

Die Systemschriftfolge ist **Segoe UI, Roboto, Arial, sans-serif**. Der Grundtext steht auf 14 px mit einer Zeilenhöhe von 1,4. Die Oberfläche benötigt keine externen Schriftdateien.

| Verwendung | Größe | Gewicht |
| --- | ---: | ---: |
| Seitentitel | 20 px | 600 |
| Wortmarke | 20 px | 720 für Bastion, 400 für Backup |
| Detailtitel | 16 px | 600 |
| Abschnitt | 14 px | 600 |
| Tabelleninhalt | 13,5 px | 400, Namen hervorgehoben |
| Werkzeuge | 13 px | 400 bis 600 |
| Tabellenkopf | 11,5 px | 600, Versalien |

Das Zeichen ist ein 28 px großes, geometrisches B. Zwei blaue horizontale Faltungen umschließen den offenen Innenraum, links sitzt ein kurzer hellblauer Steg. Der Schriftzug setzt Bastion kräftig und Backup schmaler in der Kontextfarbe. Auf sehr kleinen Displays bleibt Bastion neben dem Zeichen stehen. Die SVG-Pfade liegen direkt in `prototyp.html` unter `logo`. Aktionssymbole verwenden 17 px große Linienzeichnungen mit einheitlicher Strichstärke. Text begleitet zentrale Aktionen. Kleine Schaltflächen erhalten 4 px Radius und mindestens 30 px Höhe. Ein gefüllter blauer Button schließt den aktiven Schritt ab. **Abbrechen** steht direkt links daneben.

| CSS-Variable | Hell | Dunkel | Verwendung |
| --- | --- | --- | --- |
| `--bg` | `#ffffff` | `#172332` | Arbeitsfläche, Formular |
| `--base` | `#f6f8fb` | `#1a293a` | Hintergrund, Fußleiste |
| `--text` | `#1b2c40` | `#edf3fa` | Namen, Werte, Beschriftungen |
| `--muted` | `#58697c` | `#abbcd0` | Kontext und Einheiten |
| `--rule` | `#d8e0e9` | `#324457` | Bereichsgrenzen und Feldrahmen |
| `--light` | `#eff3f8` | `#243446` | Zurückhaltende Flächen |
| `--head` | `#e9f0f8` | `#25384d` | Tabellenkopf |
| `--hover` | `#edf5fc` | `#223b56` | Zeile unter dem Mauszeiger |
| `--sel` | `#dcecff` | `#214670` | Gewählte Zeile |
| `--brand` | `#135eb6` | `#8cc2ff` | Akzent, Links und aktive Reiter |
| `--positive` | `#197853` | `#64d0a6` | Erfolgreich, aktuell |
| `--warning` | `#996004` | `#ffd181` | Überfällig, ohne Backup |
| `--negative` | `#bc3837` | `#ff968e` | Fehler, blockierende Prüfung |

Gefüllte Primäraktionen verwenden in beiden Modi Weiß auf `#115db8`, beim Überfahren auf `#07458f`. Die Plattformen erscheinen als gleichwertige Textwerte. Farbe ist für die Auswahl und für Betriebsmeldungen reserviert. Der [Dunkelmodus](ansichten/06-dunkelmodus.png) übernimmt die Geometrie der hellen Ansicht.

## Bei kleinerem Fenster

| Verfügbarer Platz | Anpassung |
| --- | --- |
| Ab 1500 px Breite | Navigation 225 px, Zeilen 40 px |
| 1211 bis 1399 px | Geringere Zellabstände bei geöffneter Vorschau |
| Bis 1210 px | Navigation 178 px, Verlaufsspalte bei offener Vorschau ausblenden |
| Bis 1060 px | 50 px breite Symbolleiste, Beschriftungen über das Menü aufklappen |
| Bis 880 px | Vorschau belegt den Listenbereich. Schließen führt zur gewählten Zeile zurück. |
| Bis 560 px | Navigation per Menü, Formularfelder untereinander, Kopf 49 px |
| Bis 760 px Höhe | Zeilen auf 34 px verdichten |

## Listen zur Auswahl eines Ziels

Die Vorschau nutzt kleine Vergleichstabellen mit 30 px Kopf und 34 px Datenzeilen. Ein Kreis markiert die einfache Auswahl. Er unterscheidet sich sichtbar von der eckigen Checkbox für mehrere VMs. Die ganze Zeile lässt sich über Klick oder Eingabetaste auswählen.

Im Reiter **Sicherungen** stehen Zeitpunkt, übertragene Daten und Prüfung nebeneinander. Im Reiter **Als neue VM** steht der gewählte Stand oben. Darunter folgen die Zielhosts mit Plattform und Erreichbarkeit sowie die Speicher mit freier Kapazität vor und nach der Kopie. Die Angabe nach der Kopie ist eine Modellrechnung. Die abschließende Prüfung lässt Quelle und Ziel in getrennten Abschnitten ändern.

## Abnahmekriterien für die Produktivoberfläche

- Jede Statusmeldung hat einen lesbaren Namen. Beispiel für den Verlauf im Screenreader ist „17. Dezember, Sicherung fehlgeschlagen, letzter Erfolg 16. Dezember um 01:58 Uhr“.
- Die Tabelle besitzt echte Spaltenüberschriften, eine Sortierschaltfläche und `aria-sort` an der aktiven Spalte. Die Auswahlbox benennt die VM. Ein eigener Link oder Button im VM-Namen öffnet die Details auch per Tastatur.
- Ein gut sichtbarer Fokusring bleibt auf heller, dunkler und ausgewählter Fläche erkennbar. Beim Schließen der Vorschau kehrt der Fokus zum Auslöser zurück. Ein Neuladen der Daten unterbricht keine Eingabe.
- Normaler Text erreicht mindestens 4,5 zu 1 Kontrast, wesentliche Symbole und Feldgrenzen 3 zu 1 gegen die Umgebung. Beide Modi und alle Auswahlzustände separat prüfen. Die Farbwerte oben dokumentieren den Entwurf.
- Bei 200 % Zoom bleiben Ziel, Fehlermeldung und Abschlussaktion erreichbar. Protokolle und Tabellen dürfen innerhalb ihres Bereichs scrollen. Die Seite selbst hat keine zweite horizontale Scrollleiste.

[Weiter zur Umsetzung](UMSETZUNG.md)
