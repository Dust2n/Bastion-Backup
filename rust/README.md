# Probestück in Rust

Liest und schreibt die Exportdatei (`*.bastion`) von Bastion: gleiches Format, gleiche Verschlüsselung, gleiche Blockgrenzen wie der Go-Code. Es beantwortet die Frage, ob sich ein Umstieg auf Rust lohnt, und ist nicht zum Einsatz gedacht.

```
export BASTION_FILE_PASSPHRASE=…
bastion-rs backup --to ORDNER --path PFAD
bastion-rs check DATEI
bastion-rs restore DATEI --to ORDNER [--full]
```

`cargo test` prüft Blockgrenzen und gefälschte Pfade. `kreuztest.py` lässt Go und Rust gegenseitig ihre Dateien lesen, `messen.py` misst beide. `kreuztest-speicher.sh` lässt beide abwechselnd im selben Blockspeicher arbeiten. In `vergleich` liegen die Gegenstücke in Go.

## Ergebnis (22.12.2026)

Kreuztest: 3078 Einträge mit allen Dateiarten von Linux, in allen vier Richtungen keine Abweichung. Beschädigte und abgeschnittene Dateien werden abgelehnt.

Gemessen auf 8 Kernen (Xeon E5-2690 v4), Quelle und Ziel im Arbeitsspeicher, mittlerer Wert (Median) aus drei Läufen. Beide Programme haben den gleichen Aufbau und gleich viele Threads.

| | Zeit Go | Zeit Rust | CPU Go | CPU Rust | RAM Go | RAM Rust |
|---|---|---|---|---|---|---|
| `/usr/lib` (1,5 GB) sichern | 3,9 s | 2,6 s | 19,6 s | 15,9 s | 409 MB | 164 MB |
| `/usr/lib` zurückspielen | 2,5 s | 1,2 s | 11,8 s | 3,9 s | 139 MB | 96 MB |
| zwei große Dateien (2,4 GB) sichern | 6,2 s | 5,3 s | 31,6 s | 25,6 s | 360 MB | 67 MB |
| zwei große Dateien zurückspielen | 2,7 s | 1,4 s | 17,0 s | 4,9 s | 152 MB | 116 MB |

Zur Einordnung:

- Go schafft schon rund 390 MB/s beim Sichern. Ein Netz mit 1 Gbit/s überträgt höchstens etwa 120 MB/s.
- Ein Teil des Unterschieds ist der Aufbau, nicht die Sprache: Der Go-Agent spricht auch bei einer Datei über seine Server-Schnittstelle und sammelt bis zu 32 MB für eine Anfrage.
- 64 MB braucht in beiden Sprachen allein die Schlüsselableitung aus dem Passwort.
- Das Blockverzeichnis des Servers wird durch Rust nicht kleiner: 5 Millionen Blöcke belegen in Go heute 576 MB, in Go mit kürzeren Einträgen 384 MB, in Rust mit denselben kürzeren Einträgen 371 MB.
