# Bastion-Backup · Schnittstelle zwischen WebUI und Server

Vertragsstand 5, Neue optionale Felder bleiben abwärtskompatibel. Umbenennungen und Einheitenwechsel vorher auf beiden Seiten abstimmen.

## Grundregeln

- Gleicher HTTPS-Ursprung, Basis `/api`, JSON in UTF-8. Zeiten in Unix-Sekunden (0 = unbekannt), Größen in Bytes, `speed` in Bytes/s, `eta` in Sekunden, `percent` 0 bis 100.
- `POST /login` setzt das HttpOnly-Cookie `bastion_session`. Jede Änderung braucht die Kopfzeile `X-Bastion: 1`.
- 401 führt zur Anmeldung. Andere Fehler kommen als Klartext und erscheinen unverändert in der Oberfläche.
- Rechte setzt der Server durch. Die Oberfläche blendet nur aus. Rechte: `viewer` (alle), `files` (`restore`, `operator`, `admin`, `super`), `operator` (`operator`, `admin`, `super`), `restore` (`restore`, `admin`, `super`), `admin` (`admin`, `super`), `super`.
- `X-Bastion-Active: 1` meldet, dass seit der letzten Anfrage jemand Maus oder Tastatur benutzt hat. Nur damit oder durch einen Schreibzugriff verlängert sich die Sitzung.
- Bei Fehlern erscheinen nie Beispieldaten. Angaben ohne Wert entfallen in den Fenstern, in Tabellen steht dafür „–“.

## Aktualisierung

- `GET /events` (SSE) meldet `job`, `agent` und `enrolled`. Vorgänge werden nach `id` ersetzt.
- Übersicht, aktive Vorgänge und Messwerte alle 10 Sekunden, alle übrigen Daten jede Minute, beim Seitenwechsel, nach jeder eigenen Aktion und zwei Sekunden nach dem Ende eines Vorgangs.

## Seit Vertragsstand 4

`GET /jobs` und `GET /audit` (admin) liefern mit `offset` eine Seite statt der neuesten Einträge. Der Server sucht, filtert und sortiert dabei über alles, was er noch hat. Ohne `offset` bleibt die Antwort wie bisher.

Antwort: `{"total","entries"}`. `total` zählt alle Treffer.

| Parameter | Bedeutung |
|---|---|
| `offset`, `limit` | erster Eintrag und Anzahl, höchstens 5000, ohne Angabe 25 |
| `q` | gesuchter Text, Groß- und Kleinschreibung egal |
| `type` (jobs), `action` (audit) | Muster, durch Komma getrennt: `*` steht für beliebigen Text, `!` schließt aus |
| `also` | Muster wie oben. Diese Einträge gelten bei `q` auch als Treffer, weil nur die Oberfläche ihren Klartext kennt |
| `status` (jobs) | `success`, `failed` oder `canceled` |
| `sort` | `time`, `name` (Rechner oder Benutzer) oder `status`, mit `-` davor absteigend. Ohne Angabe `-time` |

- `jobs` enthält hier nur beendete Vorgänge, bei Wiederherstellungen mit `restore`. Ein Nachweis, dessen Vorgang gelöscht ist, steht als eigener Eintrag dabei.
- `audit` enthält auch gescheiterte Vorgänge: `{"job"}` statt `time`, `user`, `action`, `detail`. Ihre `action` ist beim Filtern `job:` und die Art, etwa `job:backup`.
- `bytes` erfolgreicher Vorgänge ist die Größe des Backups, wenn der Agent keinen Zwischenstand gemeldet hat.

## Seit Vertragsstand 3

| Route | Ergänzung |
|---|---|
| `GET /server-update` (admin) | `version`, `obstacle` (Grund, warum es hier nicht geht), `running`, `uploaded` (`version`, `sha256`, `size`), `last` (`ok`, `from`, `to`, `time`, `message`). `POST` lädt das Paket als Inhalt der Anfrage hoch, `DELETE` verwirft es, `POST /server-update/install` mit `sha256` installiert (alle drei super) |
| `GET /agents`, `GET /agents/{id}` | `physical`: echter Rechner, keine VM |
| `GET /agents/{id}` | `hardware`: `manufacturer`, `model`, `serial`, `cpu`, `threads`, `memory`. `null`, wenn kein Agent sie meldet |
| `GET /manual` | `html`: das Handbuch. Verweise darin haben die Form `#Handbuch/sprungmarke` |
| `GET /me` | `source` (leer = lokal, `ad`), `delete_approval` |
| `GET /snapshots` | `locked_until`: vorher löscht niemand die Sicherung |
| `GET /users` | `source` |
| `GET /deletion-requests` (admin) | `[{"id","kind","title","user","own","time","state","by","snapshot_id"}]`. `kind`: `snapshot`, `agent`, `approval_off`. `state`: `open`, `approved`, `rejected`, `withdrawn`, `gone` |
| `DELETE /agents/{id}?snapshots=1` | antwortet mit `requested` (Löschung der Sicherungen beantragt) oder `locked` (Anzahl gesperrter Sicherungen, die bleiben) |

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
| Vorgänge | `POST /jobs/{id}/cancel` (Wiederherstellungen: files), `POST /jobs/{id}/retry` | operator |
| Speicherziele | `POST /storages`, `PUT /storages/{id}`, `DELETE /storages/{id}`, `POST /plans/{id}/move` | admin |
| Sicherung prüfen, aufbewahren | `POST /snapshots/{id}/verify` (files), `POST /snapshots/{id}/keep` | operator |
| Sicherung löschen ohne Freigabe | `DELETE /snapshots/{id}`, 409 bei Sperrfrist oder eingeschalteter Freigabe | admin |
| Löschung beantragen | `POST /deletion-requests` mit `snapshot_id` oder `approval_off` (super) | admin |
| Über Antrag entscheiden | `POST /deletion-requests/{id}/approve`, `POST /deletion-requests/{id}/reject` (eigener Antrag: zurückziehen) | admin |
| Dateien zurückspielen | `POST /snapshots/{id}/restore` | files |
| Ordner eines Systems ansehen | `GET /agents/{id}/browse?path=`, für eine Freigabe mit Anmeldung `POST` mit `path`, `share_user`, `share_password` | admin |
| System oder VM wiederherstellen | `POST /snapshots/{id}/restore-image`, `POST /snapshots/{id}/restore-vm` | restore |
| Sicherung exportieren | `POST /snapshots/{id}/export` mit `passphrase`, `volume`, `folder` (admin). Ohne `folder` kommt `url` für den Download zurück: einmalig, 5 Minuten gültig | restore |
| Exportdatei importieren | `POST /import-file?path=&target=`, Passwort als Base64 in `X-Bastion-Passphrase`, ohne `path` ist der Inhalt der Anfrage die Datei | admin |
| Verwaltung | `users`, `PUT /users/{id}` (super), `password`, `settings`, `settings/web-certificate`, `server-backup`, `maintenance/gc`, `maintenance/scrub`, `rescue/build` | admin (eigenes Passwort: alle) |
| Active Directory testen | `POST /settings/test-directory` mit `name`, `password` | super |

- `PUT /plans/{id}` überschreibt alle Felder. Der Assistent sendet deshalb auch Felder zurück, die er nicht anzeigt: Dateipfade, Ausschlüsse, Gruppen und eigene Cron-Zeitpläne.
- `next` bei Aufträgen darf ein Zeitstempel oder ein Text sein.
- Bei der Sicherung eines Hosts mit mehreren VMs wählt die Oberfläche eine VM aus und sendet deren `key` als `volume`.
- Installationscodes stehen nur im geöffneten Fenster und werden nicht gespeichert.

## Im Server noch nicht vorhanden

Die Oberfläche kennzeichnet diese Punkte im Serverbetrieb oder blendet sie aus. In der Demo sind sie gestaltet und bedienbar.

1. **Aufträge:** einmaliger Start, Start nach einem anderen Auftrag, jährliche Aufbewahrung, Skripte, Zeitfenster, Prüfung direkt nach der Sicherung, Benachrichtigung je Auftrag.
2. **Speicher:** NFS, Warnschwelle je Ziel.
3. **Wiederherstellung:** Instant Recovery.
4. **Verwaltung:** Webhooks, Netzwerkeinstellungen, Hochladen eines `.deb`-Updates.
5. **Systemdetails:** Agenten melden Prozessor und Arbeitsspeicher nicht.

Auch in der Demo noch nicht enthalten: Wiederherstellung einzelner Festplatten und Partitionen, Netzwerkfreigabe als Ziel, Wartungsmodus und Diagnosedaten.

## Plattform und Cluster

- `platform` je System ist optional: `proxmox`, `hyper-v`, `esxi` oder `Bare Metal`. Ohne Angabe erkennt die Oberfläche die Plattform aus den Gerätedaten, sonst erscheint ein neutrales Symbol.
- `cluster_id` und `cluster_name` je Host sind optional. Nur ausdrücklich gemeldete Cluster erscheinen als Cluster, sonst werden Hosts nach Plattform gruppiert.
- VMs stehen in `vms` beim Host. Ein positiver Wert in `gone` blendet eine VM aus.

## Seiten außerhalb dieses Projekts

Acronis-Import, Agent-Verteilung per Push, Starttests, Rettungssysteme mit PXE und die Hinweise zu geklonten Maschinen liegen als einfache Module in `internal/server/webext`.
