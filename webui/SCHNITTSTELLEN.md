# Bastion-Backup · Schnittstelle zwischen WebUI und Go-Server

Vertragsstand 3, Grundlage ist der Go-Server ab 0.6.0. Neue optionale Felder bleiben abwärtskompatibel. Umbenennungen und Einheitenwechsel vorher auf beiden Seiten abstimmen.

## Grundregeln

- Gleicher HTTPS-Ursprung, Basis `/api`, JSON in UTF-8. Zeiten in Unix-Sekunden (0 = unbekannt), Größen in Bytes, `speed` in Bytes/s, `eta` in Sekunden, `percent` 0 bis 100.
- `POST /login` setzt das HttpOnly-Cookie `bastion_session`. Jede Änderung braucht die Kopfzeile `X-Bastion: 1`.
- 401 führt zur Anmeldung. Andere Fehler kommen als Klartext und erscheinen unverändert in der Oberfläche.
- Rechte setzt der Server durch. Die Oberfläche blendet nach Rolle (`viewer`, `operator`, `admin`) nur aus.
- Bei Fehlern erscheinen nie Beispieldaten. Fehlende Werte stehen als „–“ oder „Nicht gemeldet“ da.

## Aktualisierung

- `GET /events` (SSE) meldet `job`, `agent` und `enrolled`. Vorgänge werden nach `id` ersetzt.
- Übersicht, aktive Vorgänge und Messwerte alle 10 Sekunden, alle übrigen Daten jede Minute, beim Seitenwechsel, nach jeder eigenen Aktion und zwei Sekunden nach dem Ende eines Vorgangs.

## Seit Vertragsstand 2

| Route | Ergänzung |
|---|---|
| `GET /server/metrics` (viewer) | `{"samples":[{"at","cpu_percent","ram_used_bytes","ram_total_bytes","tx_bytes_per_second","rx_bytes_per_second"}]}`, aufsteigend, ein Wert je 15 Sekunden, letzte 60 Minuten. Nur im Arbeitsspeicher, nach einem Neustart leer. Unter Windows immer leer |
| `GET /dashboard` | `systems_total` (Agenten und VMs), `last_backup_finished` (`null`, wenn es noch keine gibt), `server_name` |
| `GET /storages` | `volume_id`, gleich für Ziele auf demselben Laufwerk |
| `GET /jobs`, `GET /jobs/{id}`, SSE `job` | `title`: kurzer Text, was der Vorgang genau macht. Ohne Angabe zeigt die Oberfläche den Namen der Vorgangsart |

Ältere Server ohne diese Felder funktionieren weiter. Dann steht „Agenten gesamt“ statt „Systeme gesamt“, und die Kurven fehlen. Eine VM mit eigenem Agent zählt zweimal, weil eine gemeinsame ID fehlt.

## Verwendete Schreibzugriffe

| Zweck | Route | Rolle |
|---|---|---|
| Sicherung starten | `POST /agents/{id}/backup` mit `plan_id` oder `vms` | operator |
| Agent aktualisieren, System bearbeiten, entfernen | `POST /agents/{id}/update`, `PATCH /agents/{id}` (operator), `DELETE /agents/{id}` | admin |
| Installationsbefehl, VMware-Host | `POST /tokens`, `POST /vmware` | admin |
| Aufträge | `POST /plans`, `PUT /plans/{id}`, `DELETE /plans/{id}`, `POST /plans/{id}/run` (operator) | admin |
| Vorgänge | `POST /jobs/{id}/cancel`, `POST /jobs/{id}/retry` | operator |
| Speicherziele | `POST /storages`, `PUT /storages/{id}`, `DELETE /storages/{id}`, `POST /plans/{id}/move` | admin |
| Sicherung prüfen, aufbewahren | `POST /snapshots/{id}/verify`, `POST /snapshots/{id}/keep` | operator |
| Sicherung löschen | `DELETE /snapshots/{id}` | admin |
| Dateien zurückspielen | `POST /snapshots/{id}/restore` | operator |
| System oder VM wiederherstellen | `POST /snapshots/{id}/restore-image`, `POST /snapshots/{id}/restore-vm` | admin |
| Verwaltung | `users`, `password`, `settings`, `settings/web-certificate`, `server-backup`, `maintenance/gc`, `maintenance/scrub`, `rescue/build` | admin (eigenes Passwort: alle) |

- `PUT /plans/{id}` überschreibt alle Felder. Der Assistent sendet deshalb auch Felder zurück, die er nicht anzeigt: Dateipfade, Ausschlüsse, Gruppen und eigene Cron-Zeitpläne.
- `next` bei Aufträgen darf ein Zeitstempel oder ein Text sein.
- Bei der Sicherung eines Hosts mit mehreren VMs wählt die Oberfläche eine VM aus und sendet deren `key` als `volume`.
- Installationscodes stehen nur im geöffneten Fenster und werden nicht gespeichert.

## Im Server noch nicht vorhanden

Die Oberfläche kennzeichnet diese Punkte im Serverbetrieb oder blendet sie aus. In der Demo sind sie gestaltet und bedienbar.

1. **Vor dem Produktivbetrieb nötig:** Vier-Augen-Freigabe beim Löschen. `DELETE /snapshots/{id}` löscht sofort. Vorschlag: `POST /deletion-requests` mit `snapshot_id`, `GET /deletion-requests`, `POST /deletion-requests/{id}/approve` und `/reject`. Selbstfreigabe und der direkte Löschweg müssen im Server gesperrt sein.
2. **Anmeldung und Rollen:** Active Directory, fünf Rollen, Abmeldung nach 30 Minuten ohne Eingabe. Automatische Abfragen und SSE dürfen diese Zeit nicht verlängern.
3. **Laufende Vorgänge:** Pausieren, Fortsetzen, Bandbreite ändern.
4. **Aufträge:** einmaliger Start, Start nach einem anderen Auftrag, jährliche Aufbewahrung, Skripte, Zeitfenster, Prüfung direkt nach der Sicherung, Benachrichtigung je Auftrag.
5. **Speicher:** NFS, Warnschwelle je Ziel.
6. **Wiederherstellung:** Instant Recovery.
7. **Verwaltung:** Webhooks, Netzwerkeinstellungen, Hochladen eines `.deb`-Updates.
8. **Systemdetails:** Agenten melden Prozessor und Arbeitsspeicher nicht.

Auch in der Demo noch nicht enthalten: Wiederherstellung einzelner Festplatten und Partitionen, Netzwerkfreigabe als Ziel, Wartungsmodus und Diagnosedaten.

## Plattform und Cluster

- `platform` je System ist optional: `proxmox`, `hyper-v`, `esxi` oder `Bare Metal`. Ohne Angabe erkennt die Oberfläche die Plattform aus den Gerätedaten, sonst erscheint ein neutrales Symbol.
- `cluster_id` und `cluster_name` je Host sind optional. Nur ausdrücklich gemeldete Cluster erscheinen als Cluster, sonst werden Hosts nach Plattform gruppiert.
- VMs stehen in `vms` beim Host. Ein positiver Wert in `gone` blendet eine VM aus.

## Seiten außerhalb dieses Projekts

Acronis-Import, Agent-Verteilung per Push, Starttests, Rettungssysteme mit PXE und die Hinweise zu geklonten Maschinen liegen als einfache Module in `internal/server/webext`.
