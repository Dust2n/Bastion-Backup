# Entwicklung

## Bauen

Benötigt Go in der Version aus `go.mod` (Go ab 1.21 lädt sie bei Bedarf selbst nach).
```powershell
.\build.ps1 -Version x.y.z
.\build.ps1 -Version x.y.z -Publish C:\BastionData   # zusätzlich Agents für Verteilung und Updates bereitstellen
```
Ergebnis in `dist\<os>-<arch>\`: `bastion-server(.exe)`, `bastion-agent(.exe)`, `VERSION`. Die Debian-Pakete baut `release.ps1`, einzeln: `go run ./tools/mkdeb -version x.y.z -arch amd64`.

## Prüfen

```powershell
go test ./...
go vet ./...
```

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
| `internal/server` | API, Weboberfläche (`web`: Build, `webext`: Zusatzseiten), Zeitplanung, Rollout, Restore-Prüfung, Server-Sicherung, PXE |
| `rescue/` | Build-Skripte für WinPE, Linux, PXE |
| `webui/` | Quellcode der Weboberfläche, siehe `webui/README.md` |

`manual.go` bettet das Handbuch (`wiki.md` und die Anleitungen aus `docs`) in den Server ein. Dort steht auch, welche Anleitungen dazugehören.
