# Bastion-Backup · WebUI

Weboberfläche in React und TypeScript. Sie läuft als Demo mit Beispieldaten oder angebunden an den Go-Server.

[Schnittstelle zum Server](SCHNITTSTELLEN.md)

## Start

Getestet unter Linux mit Node 22.22.1 und npm 9. Bei einer frischen Kopie zuerst `npm ci` ausführen.

**Demo** mit 182 simulierten Systemen, ohne Anmeldung und ohne Server:

```sh
npm run dev -- --host 127.0.0.1 --port 5184 --strictPort
```

Neuladen setzt die Demo zurück. Gespeichert werden nur Erscheinungsbild, Anzeigegröße und ob die Seitenleiste offen ist.

**Entwicklung gegen einen echten Server.** `/api` wird an `BASTION_URL` weitergeleitet (Standard `https://127.0.0.1:8443`):

```sh
BASTION_URL=https://127.0.0.1:8443 npm run dev:server -- --host 127.0.0.1 --port 5184 --strictPort
```

Achtung: Alle Aktionen wirken dort sofort, auch das Löschen von Sicherungen.

## Umfang

| Seite | Inhalt |
|---|---|
| Übersicht | Offene Punkte oder „Alle Systeme gesichert“, Cluster und Nodes mit Zustand, Speicherbelegung, Sicherungen der letzten 30 Tage |
| Systeme | Nach Cluster gruppiert, VMs ausklappbar, Schnellfilter für Offline, überfällige Sicherung und Updates, Dreipunktmenü, Details, Mehrfachauswahl, System hinzufügen |
| Sicherungen | Aufträge mit Assistent, Zeitplan |
| Wiederherstellung | Sicherungsstände mit Assistent, durchgeführte Wiederherstellungen |
| Aktivitäten | Laufend mit Fortschritt und Restzeit, Verlauf, abbrechen und wiederholen |
| Speicher | Ziele anlegen, bearbeiten, prüfen, entfernen, Sicherungen verschieben |
| Verwaltung | Allgemein, Auslastung, Benutzer, Freigaben, Protokolle, Benachrichtigungen, Netzwerk, Zertifikate, Updates und Wartung |
| Handbuch | Inhalt aus `wiki.md` und `docs`, Suche, Drucken |

Funktionen, die der Server noch nicht kennt, sind im Serverbetrieb gekennzeichnet und in der Demo bedienbar. Die Liste steht in [SCHNITTSTELLEN.md](SCHNITTSTELLEN.md).

## Gestaltungsregeln

- Jede Angabe steht nur an einer Stelle. Tabellen zeigen höchstens fünf Angaben, alles Weitere steht im Detailfenster nach einem Klick auf den Namen.
- Höchstens eine orange Hauptaktion je Seite, rechts neben dem Titel.
- Orange bedeutet Aktion, Auswahl oder laufender Fortschritt. Rot und Gelb stehen nur für Fehler und Warnungen.

## Aufbau

- `src/api.ts` lädt und aktualisiert die Daten, `src/actions.ts` enthält alle Aktionen für Demo und Server.
- `src/demo.ts` enthält die Beispieldaten. Sie fehlen im Server-Build.
- `src/ui.tsx` enthält Tabelle, Reiter, Menü, Fenster und Formularteile, die übrigen Dateien je eine Seite oder einen Assistenten.
- Farben und Maße stehen als Variablen am Anfang von `src/style.css`. Schrift und Bedienelemente haben feste Größen, die Grundschrift ist 14 px.
- Reiter und Vorgänge haben eigene Adressen, zum Beispiel `#Sicherungen/Zeitplan` und `#/jobs/42`.

## Builds

- `npm run build` erzeugt die Demo in `dist/`.
- `npm run build:server` erzeugt die Version für den Server in `dist-server/`.

Der Go-Server bettet `internal/server/web` ein. Nach jeder Änderung den Inhalt dieses Ordners vollständig durch `dist-server/` ersetzen und mit einchecken; die CI vergleicht beide. Einige Seiten liegen noch als einfache Module in `internal/server/webext`, der Server bindet sie beim Ausliefern ein. `go build` selbst braucht kein Node.

## Tests

`npm test` baut Demo und Serverfassung neu und prüft diese Dateien. Nötig ist Google Chrome unter `/usr/bin/google-chrome` (anderer Pfad über die Variable `CHROME`), aber kein Server. Einzelne Testdateien wie `node --test tests/ui.mjs` prüfen den zuletzt gebauten Stand.

- `tests/ui.mjs` bedient die Demo: alle Seiten in drei Fenstergrößen, Assistenten, Menüs und Export.
- `tests/server.mjs` bildet die API nach und prüft je Aktion Route, Inhalt und CSRF-Kopfzeile, dazu Rollen und ältere Server.

Sicherungen und Wiederherstellungen ganzer Systeme und VMs lassen sich so nicht prüfen. Dafür ist ein Test mit echten Rechnern nötig.
