# Entwicklung

## Bauen

Benötigt Go in der Version aus `go.mod` (Go ab 1.21 lädt sie bei Bedarf selbst nach).
```powershell
.\build.ps1 -Version x.y.z
.\build.ps1 -Version x.y.z -Publish C:\BastionData   # zusätzlich Agents für Verteilung und Updates bereitstellen
```
Ergebnis in `dist\<os>-<arch>\`: `bastion-server(.exe)`, `bastion-agent(.exe)`, `VERSION`. Alle Pakete für ein Release baut unter Linux `tools/release.sh x.y.z`, unter Windows `release.ps1` (dort zusätzlich mit Installer).

## Prüfen

```powershell
go test ./...
go vet ./...
```
Die CI macht außerdem mit den fertigen Paketen den Praxistest `tools/praxistest.py`: letztes Release installieren, sichern, aktualisieren, zurückspielen, exportieren und importieren, Server verlieren und wieder aufbauen. Danach vergleicht er jede Datei. Er läuft nur auf einem System ohne Bastion. Bei einem Pull Request baut die CI Pakete nur, wenn sich an deren Bau, den Bibliotheken oder der Datenbank etwas ändert. Auf `main` und beim Release laufen immer alle Prüfungen.

Neue Versionen der Bibliotheken schlägt Dependabot wöchentlich als Pull Request vor. Ändert ein Vorschlag die Weboberfläche, meldet die CI einen veralteten Build. Dann die Oberfläche neu bauen, siehe `webui/README.md`.

## Aufbau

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
| `internal/server` | API, Weboberfläche (`web`: Build, `webext`: Zusatzseiten), Zeitplanung, Rollout, Restore-Prüfung, Server-Backup, PXE |
| `rescue/` | Build-Skripte für WinPE, Linux, PXE |
| `webui/` | Quellcode der Weboberfläche, siehe `webui/README.md` |

## Veröffentlichen

**Release:** Auf GitHub unter **Actions → CI → Run workflow** die Version eintragen, zum Beispiel `0.7.0`. Sind alle Prüfungen bestanden, legt die CI Tag und Release an, mit allen Paketen, Prüfsummen und den Änderungen seit der letzten stabilen Version. Mit Zusatz (`0.7.0+test1`) wird es eine Vorabversion. Als Entwurf lässt sich der Text vor dem Veröffentlichen bearbeiten. Ein von Hand angelegtes Release mit einem Tag wie `v0.7.0` ergänzt die CI um die Pakete.

**Zwischenstand:** Nach jeder Änderung an `main` liegen die Pakete 14 Tage beim jeweiligen Lauf unter **Actions**, ganz unten bei „Artifacts“. Ihre Version liegt zwischen dem letzten und dem nächsten Release, das nächste Release lässt sich also normal darüber installieren.

## Handbuch

`manual.go` bettet das Handbuch (`wiki.md` und die Anleitungen aus `docs`) in den Server ein. Dort steht auch, welche Anleitungen dazugehören.
