# Entwicklung

## Bauen

```bash
tools/release-rust.sh x.y.z
```
Baut unter Linux alle Pakete eines Releases nach `out`. Was der Bau braucht, steht oben im Skript.

## Prüfen

Die einzelnen Prüfungen stehen in [rust/README.md](../rust/README.md#prüfen), die der Weboberfläche in [webui/README.md](../webui/README.md#tests).

Die CI macht außerdem mit den fertigen Paketen den Praxistest `tools/praxistest.py`: letztes Release installieren, sichern, aktualisieren, zurückspielen, exportieren und importieren, Server verlieren und wieder aufbauen. Danach vergleicht er jede Datei. Er läuft nur auf einem System ohne Bastion. Bei einem Pull Request baut die CI Pakete nur, wenn sich an deren Bau, den Bibliotheken oder der Datenbank etwas ändert. Auf `main` und beim Release laufen immer alle Prüfungen.

Neue Versionen der Bibliotheken schlägt Dependabot wöchentlich als Pull Request vor. Ändert ein Vorschlag die Weboberfläche, meldet die CI einen veralteten Build. Dann die Oberfläche neu bauen, siehe `webui/README.md`.

## Aufbau

| Verzeichnis | Inhalt |
|---|---|
| `rust/` | Server und Agent, siehe [rust/README.md](../rust/README.md) |
| `webui/` | Quellcode der Weboberfläche, siehe [webui/README.md](../webui/README.md) |
| `internal/server/` | was der Server von der Weboberfläche einbettet: `web` (Build) und `webext` (Zusatzseiten) |
| `rescue/` | Build-Skripte für WinPE und das Linux-Rettungssystem |
| `packaging/`, `tools/` | Debian-Paket, Bau und Praxistest |

Bis 0.7.0 war Bastion in Go geschrieben. Dieser Code liegt im [Tag v0.7.0](https://github.com/Dust2n/Bastion-Backup/tree/v0.7.0), die Vergleichsprogramme zwischen Go und Rust zuletzt in [v0.8.0+rc24](https://github.com/Dust2n/Bastion-Backup/tree/v0.8.0+rc24/rust).

## Veröffentlichen

**Release:** Auf GitHub unter **Actions → CI → Run workflow** die Version eintragen, zum Beispiel `0.7.0`. Sind alle Prüfungen bestanden, legt die CI Tag und Release an, mit allen Paketen, Prüfsummen und den Änderungen seit der letzten stabilen Version. Mit Zusatz (`0.7.0+test1`) wird es eine Vorabversion. Für Debian ist `0.9.0+rc1` neuer als `0.9.0`: Nach einer Vorabversion braucht das stabile Release deshalb eine höhere Nummer, sonst lehnt der Server das Update als älter ab. Als Entwurf lässt sich der Text vor dem Veröffentlichen bearbeiten. Ein von Hand angelegtes Release mit einem Tag wie `v0.7.0` ergänzt die CI um die Pakete.

**Zwischenstand:** Nach jeder Änderung an `main` liegen die Pakete 14 Tage beim jeweiligen Lauf unter **Actions**, ganz unten bei „Artifacts“. Ihre Version liegt zwischen dem letzten und dem nächsten Release, das nächste Release lässt sich also normal darüber installieren.

## Handbuch

`rust/server/src/manual.rs` bettet das Handbuch (`wiki.md` und die Anleitungen aus `docs`) in den Server ein. Dort steht auch, welche Anleitungen dazugehören.
