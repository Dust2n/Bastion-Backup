# Testnachweis

Was nachweislich funktioniert, womit es geprüft wurde und was noch offen ist.

**Neuer Eintrag:** Datum, Version, was geprüft wurde und das Ergebnis, auch wenn es gescheitert ist. Keine echten Rechnernamen, Adressen oder Zugangsdaten.

| Zeichen | Bedeutung |
|---|---|
| ✅ | bestanden |
| ❌ | gescheitert, Grund steht dabei |
| ⏳ | begonnen, Ergebnis fehlt noch |

## Automatisch bei jeder Änderung

[Alle Läufe mit Protokoll](https://github.com/Dust2n/Bastion-Backup/actions/workflows/ci.yml). Eine Version erscheint nur, wenn alle Prüfungen bestanden sind. Der Praxistest installiert dabei die fertigen Pakete, sichert, aktualisiert, spielt zurück, baut den Server neu auf und vergleicht jede Datei. Was die einzelnen Testprogramme prüfen, steht unter [Prüfen](../rust/README.md#prüfen).

## Echte Hardware

| Datum | Version | Rechner | Geprüft | Ergebnis |
|---|---|---|---|---|
| 24.12.2026 | 0.8.0+rc2 (Vorstand) | Büro-PC, Windows 11 Pro 25H2, NVMe (AHCI), 53,7 GiB belegt | Windows-Rettungs-ISO über Ventoy gestartet, Netzwerk und Server erreichbar | ✅ |
| 24.12.2026 | 0.8.0+rc2 (Vorstand) | derselbe | Installiertes Windows finden | ❌ Die Windows-Partition hatte keinen Laufwerksbuchstaben. Behoben, danach ✅ |
| 24.12.2026 | 0.8.0+rc2 (Vorstand) | derselbe | USB-NVMe (954 GiB) im Rettungssystem formatiert und den PC darauf gesichert, anfangs rund 250 MiB/s | ✅ |
| 24.12.2026 | 0.8.0+rc1 (Server) | derselbe | Die Datei im Browser am Server importiert, 40,7 GiB | ✅ im zweiten Anlauf. Beim ersten brach die Übertragung nach 5 % ab, Ursache nicht geklärt |
| 24.12.2026 | 0.8.0+rc2 | zweiter Büro-PC, gleiches Modell, anderes Gerät | Dieses Backup vom Server zurückgespielt, 40,7 GiB in 8:18 Minuten | ✅ |
| 24.12.2026 | 0.8.0+rc2 | derselbe zweite PC | Zurückgespieltes Windows startet, Anmeldung klappt, Geräte-Manager ohne Warnungen | ✅ |
| 25.12.2026 | 0.8.0+rc8 | Büro-PC, gleiches Modell, Windows 11 Pro 26H2, NVMe, 82 GB belegt | Agent mit dem Befehl aus „Mit Befehl installieren“ von Hand installiert, verbindet sich | ✅ |
| 25.12.2026 | 0.8.0+rc8 | derselbe | Ganzes System im laufenden Betrieb auf ein NAS gesichert, anwendungskonsistent, 63,4 GiB in 18 Minuten, davon 19,8 GiB neu übertragen | ✅ |
| 26.12.2026 | 0.8.0+rc9 (Server) | derselbe | Dieses Backup über die Weboberfläche auf denselben PC zurückgespielt, 63,4 GiB, 11:46 Minuten für das Abbild, 15 Minuten mit Neustarts. Windows startet, der Agent meldet sich ohne Eingriff wieder | ✅ |

## Quer zwischen den Hosts

Echter ESXi-Host (7.0.3), Proxmox-VE-Host und Hyper-V-Host (Windows Server 2025), jeweils selbst als VM. „Gleich“ heißt: Die neue VM wurde wieder gesichert, die Prüfsummen aller Platten stimmen überein. Programme: `quertest.py`, `esxtest.py`.

| Datum | Version | Geprüft | Ergebnis |
|---|---|---|---|
| 31.12.2026 | 0.9.0 (Vorstand) | Hyper-V-Cluster: Knoten mitten im Backup hart ausgeschaltet | ✅ Die VM läuft nach gut 4 Minuten auf einem anderen Knoten, 201 Prüfsummen gleich, kein Checkpoint übrig, nächstes Backup erfolgreich. Der Auftrag steht auf „läuft“, bis der Knoten zurück ist, dann gescheitert |
| 31.12.2026 | 0.9.0 (Vorstand) | Windows-VM von Hyper-V nach Proxmox | ✅ startet mit Secure Boot, 201 Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-VM vom Hyper-V-Cluster auf einen einzelnen Hyper-V-Host | ✅ startet, 201 Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Windows Server 2025 als VM von einem Hyper-V-Host, laufend gesichert, zurück nach Hyper-V und ESXi | ✅ anwendungskonsistent, 201 Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Starttest auf ESXi: ESXi-VM | ✅ Antwort nach 15 Sekunden, Testkopie entfernt |
| 31.12.2026 | 0.9.0 (Vorstand) | Starttest auf Hyper-V: ESXi-VM und Linux-Systemabbild | ✅ |
| 31.12.2026 | 0.9.0 (Vorstand) | ESXi-VM mit eigenem Snapshot | ✅ klar abgelehnt, Snapshot unberührt |
| 31.12.2026 | 0.9.0 (Vorstand) | Windows Server 2025 (UEFI, Secure Boot) als VM aus Proxmox nach ESXi und Hyper-V | ✅ startet, 201 Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Windows mit BIOS und MBR, Systemabbild als VM nach ESXi und auf ein Hyper-V-Cluster (Generation 1) | ✅ startet, Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Windows mit UEFI und NVMe, Systemabbild als VM nach Proxmox | ✅ startet, Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-VM aus Proxmox nach Proxmox (mit MAC-Adresse) und Hyper-V | ✅ startet, Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-VM aus Proxmox mit dem Cloud-Kernel von Debian nach ESXi | ❌ startet, aber ohne Netz: Dem Kernel fehlt e1000e. Linux bekommt jetzt VMXNET3, danach ✅ auch als Systemabbild, Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | ESXi: „Original ersetzen“ auf einem anderen Host mit MAC-Adresse, bei laufendem Original, Abbruch mitten im Zurückspielen | ✅ ersetzt, bei laufendem Original abgelehnt, nach dem Abbruch bleibt nichts zurück |
| 31.12.2026 | 0.9.0 (Vorstand) | Debian 13 mit BIOS, MBR und LVM, Systemabbild als VM nach ESXi, Proxmox und auf ein Hyper-V-Cluster | ✅ startet, Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Hyper-V-Cluster, Nachtest: gedrosseltes Backup, Live-Migration nach 40 Sekunden, der alte Knoten las danach noch über 5 Minuten | ✅ Der Checkpoint blieb bis zum Ende des Lesens und war 25 Sekunden später weg. Zurückgespielt, Prüfsummen gleich. Ein von Hand angelegter Wiederherstellungsprüfpunkt blieb unangetastet und steht als Warnung am Backup |
| 31.12.2026 | 0.9.0 (Vorstand) | Hyper-V-Cluster: Backup direkt nach der Live-Migration | ✅ Nach 43 Sekunden lief es von selbst auf dem neuen Knoten |
| 31.12.2026 | 0.9.0 (Vorstand) | Hyper-V: Agent mitten im Backup beendet | ✅ Checkpoint 17 Sekunden nach dem Neustart entfernt, Auftrag wiederholt |
| 02.01.2027 | nach 0.9.0 | vCenter 7.0.3 mit drei ESXi-Hosts: Backup einer laufenden VM | ❌ mit 0.9.0: Bastion verlangte vom ESXi-Host das Zertifikat des vCenters. Lag die Hilfs-VM auf einem anderen Host als die VM, wartete jede Platte auf deren Sperre. Behoben, danach ✅ auf zwei Hosts nacheinander, auch nach einem hart abgebrochenen Backup. Zurückspielen nicht geprüft |
| 02.01.2027 | nach 0.9.0 | vCenter 7.0.3: Cluster, ESXi-Hosts und VMs in der Liste, eine ausgeschaltete VM wechselt den Host | ✅ nach 72 Sekunden unter dem neuen Host, Backup über das vCenter geht weiter, `vCLS-…` erscheint nicht |
| 02.01.2027 | nach 0.9.0 | Über das vCenter auf einen gewählten ESXi-Host (NFS und VMFS): VMs aus vCenter, Hyper-V-Cluster und Proxmox, Linux-Systemabbild | ✅ starten mit Netz, Prüfsummen gleich, wo die VM Testdateien hat. Die Linux-VM aus Proxmox ist im Gast an ihre MAC-Adresse gebunden (netplan), mit der neuen blieb sie ohne Netz, mit der alten ging es, auf ESXi wie auf Hyper-V |
| 02.01.2027 | nach 0.9.0 | Über das vCenter: Windows-VM mit 107-GB-Platte aus Proxmox, davon 16 GB belegt | ❌ Abbruch nach 13 Minuten: In einem großen leeren Bereich schickte Bastion nichts, der Host gab nach 50 Sekunden auf. Behoben, danach ✅ in 14 Minuten, dazwischen 80 Sekunden pausiert, Windows startet mit Netz |
| 02.01.2027 | nach 0.9.0 | „Original ersetzen“ über das vCenter auf einem anderen Host, mit MAC-Adresse | ✅ zwei VMs, eine davon mit Prüfsummen |
| 02.01.2027 | nach 0.9.0 | VMs aus dem vCenter nach Hyper-V (einzeln und hochverfügbar auf das CSV) und Proxmox, Windows-VM aus Proxmox nach Hyper-V | ✅ starten, Prüfsummen der Testdateien gleich, auch mit BIOS |
| 02.01.2027 | nach 0.9.0 | vCenter: vMotion mitten im Backup, Live-Migration im Hyper-V-Cluster mitten im Backup | ✅ beide Backups erfolgreich, kein Snapshot, Checkpoint oder Hilfs-VM übrig, das nächste Backup geht am neuen Host weiter |
| 02.01.2027 | nach 0.9.0 | vCenter: Backup und Wiederherstellung mitten in der Übertragung abgebrochen | ✅ nichts bleibt zurück, das Original ist unberührt |
| 02.01.2027 | nach 0.9.0 | Ungültige Ziele: unbekannter Host, fremder oder fehlender Speicher, Systemabbild auf einem Test mit Netz | ✅ klar abgelehnt |
| 02.01.2027 | nach 0.9.0 | Starttest auf Hyper-V: VM aus dem vCenter und Linux-Systemabbild | ✅ |
| 02.01.2027 | nach 0.9.0 | Liste der Systeme mit einem echten Proxmox-Host | ❌ Der Filter „Proxmox“ erschien nicht, und im Formular für Starttests hießen ESXi-Hosts „Hyper-V“. Behoben, danach ✅ |
| 02.01.2027 | nach 0.9.0 | vCenter: ESXi-Host mitten im Backup hart ausgeschaltet | ✅ Der Auftrag scheitert nach 150 Sekunden mit Ursache, HA startet die VM nach 161 Sekunden auf einem anderen Host. Das nächste Backup dort ist erfolgreich und räumt den alten Snapshot weg |
| 02.01.2027 | nach 0.9.0 | Über das vCenter auf einen Datastore, der mitten in der Übertragung voll wird | ❌ Nichts blieb zurück, die Meldung war aber nur „500 Internal Server Error“. Behoben, danach ✅ „Datastore … ist voll“. Der Host meldet es erst am Ende der Platte |
| 02.01.2027 | nach 0.9.0 | Server-Update mit einem Paket, dessen Programm eine andere Version trägt | ✅ Nach 180 Sekunden lief die alte Version mit allen Daten wieder. Bei einem laufenden Auftrag lehnt der Server das Update ab |
| 02.01.2027 | nach 0.9.0 | vCenter sichert sich selbst: VCSA mit 17 Platten, 628 GB, auf einem NFS-Datastore | ✅ anwendungskonsistent in 93 Minuten, kein Snapshot und keine Hilfs-VM übrig. Zurückspielen nicht geprüft |
| 02.01.2027 | nach 0.9.0 | Über das vCenter auf einen Host, der gerade in den Wartungsmodus ging | ❌ sofort abgebrochen, aber mit einer englischen Meldung. Behoben, danach ✅ „Der ESXi-Host ist im Wartungsmodus“ |
| 02.01.2027 | nach 0.9.1 | Windows Server 2019 aus einem Acronis-Archiv importiert, als neue Maschine mit Netzwerk über das vCenter auf zwei ESXi-Hosts (NFS und VMFS) | ✅ starten, bekommen per DHCP eine Adresse, 201 Prüfsummen gleich. Mit 0.9.1 lehnte der Server das ab |
| 02.01.2027 | nach 0.9.1 | Diagnosedaten von einem Server mit vCenter und Windows-Agent | ✅ 12 KB in 3 Sekunden, Protokoll des Windows-Agents dabei, keine Passwörter |
| 02.01.2027 | nach 0.9.1 | Zeitzone, NTP-Server und Uhrzeit auf Ubuntu 24.04 einstellen, auch mit einem Windows-Domänencontroller als Zeitserver | ✅ Die Zeitzone gilt sofort. Zeitserver ohne Antwort werden genannt, weites Vorstellen bei gesperrten Backups wird abgelehnt |
| 02.01.2027 | nach 0.9.2 | Windows-VM mit einer Platte von 107 GB über das vCenter auf einen Datastore mit 32,6 GB frei | ✅ 20,8 GB geschrieben, Windows startet bis zur Anmeldung |
| 02.01.2027 | nach 0.9.2 | Gesperrtes Backup löschen, nachdem die Uhr über die Weboberfläche vorgestellt wurde: von Hand nach einem Rücksprung und mit eigenem Zeitserver in Schritten von 23 Stunden | ❌ Mit 0.9.2 ließ es sich löschen. Behoben, danach ✅ auch nach Neustart von Dienst und Rechner abgelehnt |
| 02.01.2027 | nach 0.9.2 | Export mit Chrome heruntergeladen (400 MB), Verbindung zweimal mittendrin gekappt | ✅ Größe und Restzeit stehen in der Download-Liste, nach „Fortsetzen“ ist die Datei gleich, nichts wird doppelt übertragen |
| 02.01.2027 | nach 0.9.2 | Hyper-V-Cluster mit drei Hosts über seinen Namen anbinden, auch mit falschem Passwort | ✅ Der Name führt zu allen drei Hosts, jeder wird einzeln geprüft. Bei falschem Passwort nennt die Meldung den Host, der geantwortet hat. Installation dabei nicht geprüft |
| 31.12.2026 | 0.9.0 (Vorstand) | ESXi 7.0 U3 ohne vCenter: laufende VM voll und inkrementell gesichert, auf einen anderen Host zurück, Systemabbild als neue VM | ✅ Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | ESXi-Host mitten im Backup hart ausgeschaltet | ✅ Der Auftrag scheitert mit Ursache, das nächste Backup räumt Hilfs-VM und Snapshot weg. Bis zur Meldung vergehen 275 Sekunden, als offline gilt der Host nach 395 |
| 31.12.2026 | 0.9.0 (Vorstand) | ESXi nach Hyper-V-Cluster, ESXi nach Proxmox, Hyper-V nach Proxmox | ✅ Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Windows Server 2025 als Systemabbild, als hochverfügbare VM direkt auf ein CSV | ✅ 201 Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Ubuntu mit ext4 direkt auf einer zweiten Platte, Systemabbild als VM nach Proxmox und ESXi | ✅ Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Hyper-V-Cluster aus drei Knoten (Windows Server 2025, S2D): VM voll und inkrementell gesichert, live umgezogen, als hochverfügbare VM auf das CSV zurückgespielt | ✅ Kette läuft auf dem neuen Knoten weiter, Clusterrolle online, 203 Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Dasselbe, Live-Migration mitten im Backup | ❌ Der Checkpoint blieb auf dem neuen Knoten stehen, das Backup meldete Erfolg. Behoben, Nachtest siehe oben |
| 31.12.2026 | 0.9.0 (Vorstand) | Dasselbe, Backup in den ersten 30 Sekunden nach der Live-Migration | ❌ Schlug auf dem alten Knoten fehl. Jetzt reiht der Server die VM auf dem neuen ein, mit `vmtest.py` ✅ |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Systemabbild als hochverfügbare VM direkt auf ein CSV, Rettungsnetz an einem Trunk-Switch mit VLAN | ✅ 1,1 GB in 2,5 Minuten, Live-Migration in 9 Sekunden, 201 Prüfsummen gleich |
| 30.12.2026 | nach 0.8.0+rc24 | Echter Proxmox-Cluster: VM auf Ceph wiederhergestellt, 77,5 GiB in 10 Minuten | ✅ |
| 30.12.2026 | nach 0.8.0+rc24 | Echter Proxmox-Cluster: Umzug einer VM auf einen anderen Knoten | ✅ richtig erkannt |
| 27.12.2026 | nach 0.8.0+rc18 | Systemabbild Windows 11 (14,2 GiB) mit dem Linux-Rettungssystem als neue VM auf ESXi und Hyper-V | ✅ Rettungssystem nach 17 und 20 Sekunden verbunden, Windows startet auf beiden |
| 27.12.2026 | nach 0.8.0+rc18 | ESXi: die entstehende VM 40 Sekunden lang immer wieder von außen eingeschaltet (57-mal) | ✅ Bastion schaltet sie aus und macht weiter, Windows startet |
| 24.12.2026 | nach 0.8.0+rc2 | ESXi, Proxmox und Hyper-V nur mit Adresse, Benutzer und Passwort angebunden, in 2, 4 und 33 Sekunden | ✅ |
| 24.12.2026 | nach 0.8.0+rc2 | ESXi direkt vom Server: VM mit drei Platten an drei Controllern zweimal gesichert, als neue VM zurück, gleich | ✅ im zweiten Anlauf. Vorher scheiterte die zweite Platte an einer wiederverwendeten Verbindung |
| 24.12.2026 | nach 0.8.0+rc2 | Linux-VM im Kreis: Proxmox → ESXi → Hyper-V → Proxmox → Hyper-V → ESXi → Proxmox, nach jedem Schritt gleich | ✅ Kopien auf ESXi, Hyper-V und Proxmox gestartet |
| 24.12.2026 | nach 0.8.0+rc2 | Netzwerkkarte bleibt dabei erhalten | ❌ Bei einer nie gestarteten VM auf ESXi fehlte sie im Backup. Behoben |
| 24.12.2026 | nach 0.8.0+rc2 | VM mit drei Platten und Netzwerkkarte im Kreis: ESXi → Hyper-V → Proxmox → ESXi → Proxmox → Hyper-V → ESXi, nach jedem Schritt gleich | ✅ |
| 24.12.2026 | nach 0.8.0+rc2 | Systemabbild Debian 13 → ESXi, startet bis zur Anmeldung | ✅ |
| 24.12.2026 | nach 0.8.0+rc2 | Systemabbild Windows Server 2025 (17,5 GiB) → ESXi, startet bis zur Anmeldung | ✅ |
| 24.12.2026 | nach 0.8.0+rc2 | Systemabbild Debian 13 → Proxmox und → Hyper-V, startet jeweils bis zur Anmeldung | ✅ |
| 24.12.2026 | nach 0.8.0+rc2 | VM-Backups von ESXi und Hyper-V mit dem Linux-Rettungssystem auf einen leeren Rechner (QEMU), starten, Prüfsumme im Gast stimmt | ✅ |
| 24.12.2026 | nach 0.8.0+rc2 | ESXi: laufende VM ohne VMware Tools gesichert und zurückgespielt; Verbindung über einen Agent statt direkt | ✅ |
| 24.12.2026 | nach 0.8.0+rc2 | ESXi: Abbruch beim Hochladen und mitten im Rettungssystem, es bleiben keine VM und keine Dateien zurück | ✅ |

## Rettungssystem in VMs

| Datum | Version | Geprüft | Ergebnis |
|---|---|---|---|
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Medium: Backup einer Proxmox-VM auf einen Rechner mit BIOS | ✅ startet, 201 Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Laufendes Windows über den Agent mit WinPE zurückgesetzt | ✅ 5:01 Minuten, 201 Prüfsummen gleich, keine Reste |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Medium ohne Netz: Rechner als Datei auf eine USB-Platte gesichert und auf eine leere Platte zurück | ✅ 58 Sekunden, startet, 201 Prüfsummen gleich, falsches Passwort gemeldet |
| 31.12.2026 | 0.9.0 (Vorstand) | Laufendes Debian 13 (BIOS, LVM) über den Agent zurückgesetzt | ✅ gelöschte Dateien wieder da, neue weg, keine Reste |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Medium: Windows mit BIOS und MBR auf eine kleinere Platte (120 auf 40 GB) | ✅ startet, Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Medium: Windows Server 2025 (UEFI, 100 GB) auf einen Rechner mit UEFI, Secure Boot und NVMe mit 32 GB | ✅ 5:46 Minuten, startet sofort, 201 Prüfsummen gleich, danach erneut gesichert |
| 31.12.2026 | 0.9.0 (Vorstand) | Dasselbe Abbild auf einen Rechner mit BIOS und SATA mit 120 GB | ✅ 5:30 Minuten, startet sofort mit MBR, 201 Prüfsummen gleich, C: nutzt die ganze Platte |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Medium, KVM, UEFI: Ubuntu 24.04 mit ext4 direkt auf einer zweiten Platte und einem LVM über zwei Platten, zurück auf zwei leere Platten | ❌ Beide Datenplatten fehlten im Systemabbild ohne Hinweis. Behoben, danach ✅ Prüfsummen gleich, das System meldet `running`. Ein RAID nennt das Backup als nicht enthalten, der Start wartet nicht darauf |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Medium: Debian 13 mit BIOS, MBR und LVM auf einen Rechner mit BIOS und kleinerer Platte (20 auf 12 GB) | ✅ startet, Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | Dasselbe Abbild auf einen Rechner mit UEFI | ❌ scheiterte erst beim Bootloader, die Platte war schon gelöscht. Jetzt lehnt das Rettungssystem den Firmware-Wechsel bei Linux vorher ab, nachgetestet in beide Richtungen ✅ Platte unverändert |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Medium, KVM, UEFI: Auf einer zweiten Platte liegt noch ein Teil der alten Volume-Gruppe | ✅ bricht ab, bevor etwas gelöscht wird, beide Platten unverändert |
| 31.12.2026 | 0.9.0 (Vorstand) | Linux-Medium, KVM: Ubuntu 24.04 auf LVM, Windows 10, Windows 11, Windows Server 2016 (BIOS), 2019, 2022 und 2025 mit Code auf eine leere Platte | ✅ alle starten, Testdateien gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | `pxetest.py`: Start über das Netz mit BIOS, UEFI und Secure Boot | ✅ |
| 30.12.2026 | nach 0.8.0+rc24 | Linux-Medium, KVM, UEFI: dieselbe Wiederherstellung von Ubuntu 24.04 auf LVM noch einmal | ✅ `/swap.img` neu angelegt (2 GiB), das System meldet `running`, 10 GiB in der Volume-Gruppe frei, LVM-Snapshot lässt sich anlegen |
| 30.12.2026 | nach 0.8.0+rc24 | Linux-Medium, KVM, UEFI: Windows Server 2025 und Windows 11 25H2 mit Code auf eine leere Platte | ✅ startet, Testdateien gleich |
| 30.12.2026 | 0.8.0+rc24 | Linux-Medium, KVM, UEFI: Ubuntu 24.04 auf LVM mit Code auf eine größere leere Platte mit anderem Controller, 2,6 GiB in 56 Sekunden | ✅ startet, Testdateien gleich. ❌ `/swap.img` fehlte, das System meldete `degraded`. ❌ Die Volume-Gruppe war danach voll, ohne Platz für Snapshots. Beides für rc25 behoben, siehe oben |
| 30.12.2026 | 0.8.0+rc24 | Linux-Medium, KVM, UEFI: Windows Server 2022 (8,5 GiB) mit Code auf eine leere Platte, 71 Sekunden | ✅ startet, Testdateien gleich |
| 30.12.2026 | 0.8.0+rc24 | Linux-Medium, KVM, alter BIOS-Modus: Windows Server 2016 mit Code auf eine leere Platte | ✅ startet, Testdateien gleich |
| 30.12.2026 | 0.8.0+rc24 | Linux-Medium, KVM, UEFI: Windows Server 2019 und Windows 10 22H2 mit Code auf eine leere Platte | ✅ startet, Testdateien gleich |
| 27.12.2026 | nach 0.8.0+rc14 | `rettungstest.py` vollständig mit dem neuen Explorer (18 Minuten) | ✅ |
| 27.12.2026 | nach 0.8.0+rc14 | Linux-Medium, Backup auswählen: Server mit 200 gespielten Rechnern, 30 VMs und über 3000 Backups. Der Rechner erkennt sein eigenes Backup und zeigt es oben, Suche nach Name, VM, Host und Datum, Konsole mit 160 und mit 80 Spalten | ✅ |
| 27.12.2026 | nach 0.8.0+rc14 | Linux-Medium: Hinweis auf die Feststelltaste beim Passwort, erscheint und verschwindet beim Umschalten | ✅ |
| 27.12.2026 | nach 0.8.0+rc14 | Weboberfläche: Laufende Vorgänge behalten bei jeder Meldung ihren Platz, Balken der Speicherbelegung gleich lang, Version im Namen der heruntergeladenen Rettungs-ISO | ✅ |
| 27.12.2026 | nach 0.8.0+rc13 | Linux-Medium, Windows 11 Pro 24H2 im alten BIOS-Modus: Backup des Agents (102.253 Dateien, 17,6 GiB) von einer NTFS-Platte auf eine leere Platte zurückgespielt | ✅ startet beim ersten Mal, `chkdsk` ohne Befund, 3095 Einträge gleich |
| 27.12.2026 | nach 0.8.0+rc13 | Linux-Medium, Windows Server 2025 im alten BIOS-Modus mit SQL Server 2022 Express, eigene Startpartition, Daten und Protokoll auf zwei Laufwerken: Backup des Agents bei rund 1500 Transaktionen pro Sekunde, zurückgespielt | ✅ startet, SQL Server auch. 195.003 Transaktionen, keine bestätigte fehlt, keine halb, `checkdb` ohne Fehler |
| 27.12.2026 | nach 0.8.0+rc13 | Derselbe Server, ausgeschaltet und vom Linux-Medium aus gesichert (116.143 Dateien, 23,1 GiB, knapp 4 Minuten), auf eine kleinere Platte zurückgespielt | ❌ Windows fand die Datenbankdatei (2 GB, 190 Bruchstücke) erst nach einer Selbstreparatur, SQL Server öffnete die Datenbank nicht. Behoben, danach ✅ 366.213 Transaktionen, alle da, `checkdb` und `chkdsk` ohne Befund |
| 27.12.2026 | nach 0.8.0+rc13 | Linux-Medium: das Backup des BIOS-Rechners mit Windows 11 auf einen Rechner mit UEFI zurückgespielt (4 Minuten) | ✅ startet, `chkdsk` ohne Befund, 3095 Einträge gleich |
| 27.12.2026 | nach 0.8.0+rc13 | Linux, `rettungstest.py` vollständig (17 Minuten), neu mit einer NTFS-Platte und einem zweiten Backup auf dieselbe Platte | ✅ Zwei Läufe davor scheiterten in Teilen: ein fehlendes Paket auf dem Testrechner, eine überlastete SSD |
| 27.12.2026 | 0.8.0+rc13 | Linux-Medium: Backup auf einer NTFS-Platte lesen, Backup auf eine NTFS-Platte schreiben | ❌ Ging beides nicht, dem Kernel des Mediums fehlt der Treiber `ntfs3`. Behoben, danach ✅ |
| 27.12.2026 | 0.8.0+rc13 | Linux-Medium: auf eine Platte sichern, auf der schon ein Backup liegt | ❌ „lässt sich nicht beschreiben“, die Suche nach Exportdateien hielt sie fest. Behoben, `rettungstest.py` prüft es seitdem |
| 27.12.2026 | 0.8.0+rc13 | Linux-Medium: Verweise und App-Verknüpfungen von Windows | ❌ Wurden zurückgespielt, aber als „konnten nicht geschrieben werden“ gemeldet. Behoben, danach ✅ keine Meldung mehr |
| 27.12.2026 | nach 0.8.0+rc12 | Rettungssystem aus dem Server-Paket: ISO von einem Server ohne eingestellte Adresse heruntergeladen und gestartet, UEFI mit Secure Boot und BIOS-Modus | ✅ findet den Server ohne Eingabe |
| 27.12.2026 | nach 0.8.0+rc12 | `rettungstest.py`, alle Teile, in zwei Läufen, mit dem Medium aus dem Server-Paket | ❌ Ein System als neue VM zurückspielen scheiterte, der Agent bekam die ISO nicht. Behoben, danach ✅. Zwei Wiederherstellungen brauchten unter Last auf einer langsamen SSD länger als 4 Minuten, ohne Last unter einer |
| 27.12.2026 | 0.8.0+rc12 | Mit dem veröffentlichten Paket: Medium gebaut, hochgeladen und Windows 11 damit zurückgespielt (2 Minuten) | ✅ startet, `chkdsk` ohne Befund |
| 26.12.2026 | nach 0.8.0+rc11 | Linux-Medium mit Windows 11 Pro 24H2 (UEFI): ganzes Windows vom Medium aus auf den Server gesichert (98.557 Dateien, 13,5 GiB, 2 Minuten) und auf eine leere Platte zurückgespielt (2 Minuten) | ✅ startet beim ersten Mal, `chkdsk` ohne Befund, `bcdedit` lesbar, 26.077 verglichene Einträge gleich: Inhalt, Zeiten, Rechte, Datenströme, Links, von Windows komprimierte Dateien. Vorher behoben: 33 kleine Dateien gingen beim ersten Start verloren; nach hartem Ausschalten der Quelle zeigte der erste Start eine Fehlerseite |
| 26.12.2026 | nach 0.8.0+rc11 | Linux-Medium, Windows 11 mit BitLocker (TPM): falscher Schlüssel abgelehnt, mit dem richtigen auf eine dabei formatierte Platte gesichert, Datei geprüft und ohne Server zurückgespielt | ✅ startet, `chkdsk` ohne Befund, Dateien gleich |
| 26.12.2026 | nach 0.8.0+rc11 | Linux-Medium, Ubuntu 24.04 im BIOS-Modus: Backup des Agents zurückgespielt, vom Medium aus gesichert (17 Sekunden) und wieder zurückgespielt | ✅ startet, alle Dienste laufen, Paketdateien unverändert |
| 26.12.2026 | nach 0.8.0+rc11 | Linux-Medium startet mit eingeschaltetem Secure Boot (Microsoft-Schlüssel), mit UEFI ohne Secure Boot und im BIOS-Modus | ✅ |
| 25.12.2026 | 0.8.0+rc3 (Medium) | Windows 11 Pro und Windows Server 2025, unbeaufsichtigt installiert, je 2 GiB Testdaten: ohne Passwort auf eine dabei formatierte USB-Platte gesichert, auf eine leere NVMe-Platte zurückgespielt | ✅ beide starten, alle 3095 Einträge gleich (Inhalt, Zeiten, Rechte). Eine Datei, die auch Windows nicht lesen konnte, wurde gemeldet |
| 24.12.2026 | 0.8.0+rc2 | Linux, `rettungstest.py` vollständig (12 Minuten). Darin: sichern auf eine dabei formatierte Platte, auf eine Freigabe ohne Passwort und auf den Server; alle drei Backups zurückgespielt und gestartet; Inhalt gleich; gesicherte Platten unverändert | ✅ |
| 24.12.2026 | nach 0.8.0+rc2 | Linux, `rettungstest.py` erneut vollständig, mit dem Agent für ESXi | ✅ |
| 25.12.2026 | 0.8.0+rc4 | Linux, `rettungstest.py` vollständig, erstmals mit NFS: auf eine NFS-Freigabe gesichert und von dort zurückgespielt, startet, Inhalt gleich | ✅ im zweiten Anlauf. Beim ersten startete einer von fünf gleichzeitigen Rechnern zu langsam für den Test |
| 24.12.2026 | 0.8.0+rc2 | Linux: Platte zum Formatieren auswählen | ❌ Auch die Systemplatte stand zur Wahl. Vor der Veröffentlichung behoben, der Test prüft es seitdem |
| 24.12.2026 | 0.8.0+rc2 | Windows Server 2025 auf NVMe ohne Laufwerksbuchstaben: USB-Platte formatiert, ohne Passwort gesichert (25,9 GiB in knapp 2 Minuten), Datei geprüft | ✅ |
| 24.12.2026 | 0.8.0+rc2 (Vorstand) | Dasselbe mit Passwort, danach „Datei prüfen“ | ✅ |
| 23.12.2026 | 0.8.0+rc2 (Vorstand) | Windows mit zwei Platten gesichert, auf zwei leere Platten zurückgespielt, danach hart ausgeschaltet: startet, Laufwerksbuchstaben und Prüfsummen gleich | ✅ |

## Server und Agent

| Datum | Version | Geprüft | Ergebnis |
|---|---|---|---|
| 31.12.2026 | nach 0.8.0+rc24 | Verlauf und Protokoll seitenweise vom Server: `lasttest.py` mit 200 Geräten (36.000 Vorgänge) höchstens 138 ms je Seite, mit 1000 Geräten (180.000 Vorgänge) höchstens 723 ms. Dazu `servertest.py` mit Wechsel zum Go-Server und zurück | ✅ |
| 31.12.2026 | nach 0.8.0+rc24 | Weboberfläche in Chromium am echten Server mit 6000 Vorgängen und 7100 Protokolleinträgen: blättern, suchen, vollständiger CSV-Export, Rückfrage bei ungespeicherten Eingaben, Fokus, Suche mit der Tastatur | ✅ Dabei gefunden und behoben: Handbuch-Treffer ragten aus der Liste, unter Zusatzreitern blieben verworfene Eingaben stehen |
| 31.12.2026 | 0.9.0 (Vorstand) | Dateien vom neu aufgesetzten Server zurück: anderer Ordner, behalten, beide behalten, überschreiben | ✅ |
| 31.12.2026 | 0.9.0 (Vorstand) | `sqltest.ps1` mit SQL Server 2022 Express, Protokoll auf einer zweiten Platte, Runde 1 und 2 | ✅ 64.533 und 192.550 Transaktionen, keine halb, Datenbanken fehlerfrei. Runde 3 fiel aus, die Laborplatte war voll |
| 31.12.2026 | 0.9.0 (Vorstand) | Anmeldung über ein Active Directory mit selbstsigniertem Zertifikat, verschachtelte Gruppen, Entzug der Gruppe, Ausfall des Controllers | ✅ |
| 31.12.2026 | 0.9.0 (Vorstand) | Update vom Paket 0.7.0 mit `apt install` | ✅ Benutzer, Rollen, Pläne, Backups, Adresse und Zertifikat bleiben, der alte Agent sichert weiter und lässt sich aktualisieren |
| 31.12.2026 | 0.9.0 (Vorstand) | Server auf einer frischen Systemplatte aus dem Server-Backup neu aufgesetzt | ✅ Agent von selbst verbunden, ein neueres Backup übernommen. ❌ `restore -force` lief auch bei laufendem Server, spätere Änderungen gingen verloren. Jetzt lehnt der Befehl das ab |
| 31.12.2026 | 0.9.0 (Vorstand) | `plattentest.py` mit vier SATA-Platten in KVM: einzelne Platte, RAID 1 mit Ausfall und Ersatz, RAID 5, 6 und 10, XFS und Btrfs | ❌ Btrfs im RAID ließ sich nicht einrichten, wenn auf den Platten vorher ein RAID mit XFS lag. Behoben, danach ✅ |
| 31.12.2026 | 0.9.0 (Vorstand) | Testlabor mit KVM: Agent aktualisiert, Systemabbild, Datenprüfung und Dateien zurück bei Ubuntu 24.04, Windows 10, Windows 11, Windows Server 2016, 2019, 2022 und 2025 | ✅ Prüfsummen gleich |
| 31.12.2026 | 0.9.0 (Vorstand) | `servertest.py`, auch mit dem Agent 0.7.0, `dateitest.py`, `vmtest.py`, `pausetest.py`, `netztest.py`, `kleintest.py`, `freigabetest.py` (SMB und NFS), `installtest.py` | ✅ |
| 31.12.2026 | 0.9.0 (Vorstand) | `lasttest.py` mit 200 gespielten Geräten und 90 Tagen Verlauf | ✅ |
| 31.12.2026 | 0.9.0 (Vorstand) | `dauertest.py` 20 Minuten: 398 Backups, 187 Rückspielungen, 39 Prüfungen, 40 harte Abstürze | ✅ jede Datei gleich. Der erste Lauf brach ab: Der Test verwechselte zwei Backups derselben Sekunde |
| 31.12.2026 | 0.9.0 (Vorstand) | `iscsitest.py` | ✅ dreimal. Beim allerersten Lauf hieß es einmal „Die Platte sda ist nicht mehr da“, das ließ sich nicht wiederholen |
| 31.12.2026 | 0.9.0 (Vorstand) | `windowstest.ps1` auf Windows Server 2025 | ✅ |
| 30.12.2026 | 0.8.0+rc24 | Testlabor mit KVM: Agent über SSH und WinRM verteilt, Systemabbild, Datenprüfung und Dateien zurück bei Ubuntu 24.04 (LVM), Windows Server 2016 und 2022 | ✅ LVM-Snapshot, VSS mit Writern, Prüfsummen gleich |
| 30.12.2026 | 0.8.0+rc24 | Dasselbe mit Windows Server 2019 und Windows 10 22H2 | ✅ |
| 30.12.2026 | 0.8.0+rc24 | Dasselbe mit Windows Server 2025 und Windows 11 25H2 | ❌ Die Datenprüfung meldete zu Unrecht, `winload.efi` fehle. In Windows 11 waren zwei Dateien von Edge und Copilot nicht lesbar (Fehler 343) |
| 30.12.2026 | nach 0.8.0+rc24 | Windows Server 2025 und Windows 11 25H2 mit neuem Server: alte Backups erneut geprüft, neu gesichert, geprüft und Dateien zurückgeholt | ✅ Prüfsummen gleich, Fehler 343 trat nicht wieder auf. Das zweite Backup von Server 2025 dauerte 18 Minuten bei nur 39 MiB neuen Daten, der Windows Defender brauchte dabei viel Rechenzeit |
| 27.12.2026 | nach 0.8.0+rc15 | `servertest.py`: Rolle nachträglich ändern, ein beförderter Administrator kann ältere Löschanträge nicht genehmigen. Als einziger Administrator direkt löschen, Freigabe ab dem zweiten | ✅ |
| 27.12.2026 | nach 0.8.0+rc15 | `servertest.py`: Speicherort mit gelöschten, noch nicht bereinigten Backups entfernen. Bereinigung und Prüfung des ganzen Speichers stehen mit Ergebnis bei den Aktivitäten | ✅ |
| 27.12.2026 | nach 0.8.0+rc15 | `iscsitest.py`: eine von Hand eingehängte Platte wird angeboten und als Speicherziel verwendet, ohne sie zu löschen | ✅ |
| 27.12.2026 | nach 0.8.0+rc15 | `pxetest.py`: Netzwerkstart ins Linux-Rettungssystem mit UEFI, mit Secure Boot und mit altem BIOS, je 2 GB Arbeitsspeicher. Die Adressen vergab ein fremder DHCP-Server. 20 bis 55 Sekunden bis zum Menü | ✅ |
| 27.12.2026 | nach 0.8.0+rc15 | `pxetest.py`: Debian 13 (altes BIOS) und Windows 11 (Secure Boot) über den Netzwerkstart gesichert, auf eine leere Platte zurückgespielt und gestartet. Debian bis zur Anmeldung, Windows (eine Vorlage) bis zur Ersteinrichtung | ✅ |
| 27.12.2026 | nach 0.8.0+rc15 | `vmtest.py`: Netzwerkstart ein- und umschalten ohne Neustart, ein belegter Port wird gemeldet, andere Dateien gibt der Server nicht heraus | ✅ |
| 27.12.2026 | 0.8.0+rc16 | `rettungstest.py` vollständig: sichern im Rettungssystem auf Platte, SMB, NFS und Server, zurückspielen auf andere Platten, als neue VM, aus einer Exportdatei und auf das laufende System selbst | ✅ |
| 27.12.2026 | 0.8.0+rc16 | Netzwerkstart mit den Dateien aus dem fertigen Paket: UEFI, Secure Boot, altes BIOS | ✅ |
| 27.12.2026 | nach 0.8.0+rc17 | Zwei Windows 11 mit derselben SID und ein Server 2025 mit eigener | ✅ Hinweis nennt genau die beiden. Die verweigerte Anmeldung zwischen ihnen ist nicht nachgestellt, das Testsystem (26100.4349) war dafür zu alt |
| 27.12.2026 | nach 0.8.0+rc17 | Betriebssystem einer VM ohne Agent über Hyper-V (Cluster, Server 2025) | ✅ „Windows Server 2025 Datacenter“ |
| 27.12.2026 | – | Neue SID mit Sysprep auf einem benutzten Windows 11 24H2 | ❌ Sysprep bricht ab: Copilot ist nur für den Nutzer installiert |
| 27.12.2026 | 0.8.0+rc17 | ESXi 7.0 U3 über die Weboberfläche hinzufügen | ❌ Der Hinweis zum Bestätigen des Zertifikats fehlte, der Host blieb offline. Auch die Hinweise auf neu installierte und kopierte Systeme fehlten. Behoben, danach ✅ mit falschem und richtigem Passwort |
| 27.12.2026 | nach 0.8.0+rc16 | `ladetest.py`, 1 Gbit/s, 40.000 kleine Dateien: gebündelt 158 statt 30 MB/s. Große Dateien unverändert, sie füllten das Netz schon vorher. Alte Agents am neuen Server und umgekehrt laufen weiter | ✅ |
| 27.12.2026 | nach 0.8.0+rc18 | Dasselbe Windows-11-Backup (14,2 GiB, 98.747 Dateien) auf demselben Hyper-V-Host als VM, mit dem Rettungssystem aus rc18 und dem neuen | ✅ C: in 5:39 statt 13:14 Minuten, Windows startet, `chkdsk` ohne Befund (vorher ein Indexfehler) |
| 27.12.2026 | nach 0.8.0+rc19 | Windows 11 (13,1 GiB, 97.998 Dateien) auf einem echten ESXi 7.0 U3 mit alter Festplatte (250 GB), `ntfs-3g` ohne Abstand zwischen den Dateien | ✅ C: in 7:33 Minuten. Die ersten 5 GiB in 2:17 statt 5:05 Minuten, belegt sind danach 5,0 statt 10 GiB |
| 27.12.2026 | nach 0.8.0+rc19 | Dasselbe auf der SSD desselben ESXi | ✅ C: in 2:59 Minuten, Windows startet |
| 27.12.2026 | nach 0.8.0+rc19 | Dasselbe auf Hyper-V (Server 2025), Platte im Arbeitsspeicher | ✅ C: in 5:53 Minuten, Windows startet, `chkdsk` ohne Befund |
| 27.12.2026 | nach 0.8.0+rc19 | ESXi: PVSCSI statt SATA während der Wiederherstellung | ❌ kein Gewinn, auf der Festplatte 6:22 und 7:16 statt 7:33 Minuten, auf der SSD 3:02 statt 2:55. Nicht übernommen |
| 28.12.2026 | nach 0.8.0+rc19 | Eigener NTFS-Schreiber statt `ntfs-3g`: Windows 11 (13,1 GiB, 98.016 Dateien) auf NTFS im Arbeitsspeicher | ✅ 33,4 → 7,4 Sekunden. `chkdsk` ohne Befund. Inhalt, Rechte, Zeiten, Streams und Verknüpfungen gleich, dazu bleiben die kurzen Dateinamen von Dateien mit mehreren Namen erhalten |
| 28.12.2026 | nach 0.8.0+rc19 | Eigener NTFS-Schreiber mit Sonderfällen (64.419 Dateien: große Ordner, Löcher, Streams, viele Verknüpfungen, lange Namen) | ✅ 11,1 → 0,9 Sekunden, `chkdsk` ohne Befund |
| 28.12.2026 | nach 0.8.0+rc19 | Eigener NTFS-Schreiber auf dem echten ESXi 7.0 U3, alte Festplatte | ✅ C: in 4:51 statt 7:33 Minuten, Windows startet. Mit 4-MB-Stücken rund 50 MB/s, mehr schafft die Platte auch roh nicht. Mit kleinen Stücken 6:58 Minuten |
| 28.12.2026 | nach 0.8.0+rc19 | Dasselbe auf der SSD desselben ESXi | ✅ Windows startet. ❌ Kein Gewinn: 2:48 bis 3:14 Minuten, vorher 2:49 bis 2:59 |
| 28.12.2026 | nach 0.8.0+rc19 | Dasselbe auf Hyper-V (Server 2025), Platte im Arbeitsspeicher | ✅ C: in 2:23 statt 5:53 Minuten, Windows startet, `chkdsk` ohne Befund |
| 28.12.2026 | nach 0.8.0+rc19 | Mehr Blöcke im Voraus holen, mehr Abrufe und Verbindungen gleichzeitig | ❌ kein Gewinn, auf Hyper-V 2:21 bis 2:32 statt 2:23 Minuten, auf der SSD 2:17 bis 3:43. Nicht übernommen |
| 28.12.2026 | nach 0.8.0+rc20 | Inkrementelles Backup von Windows 11 (116.000 Dateien), Dateiangaben mit acht Threads im Voraus | ✅ C: in 27 bis 33 statt 122 Sekunden, ganzes Backup in 45 bis 53 statt 143 Sekunden |
| 28.12.2026 | nach 0.8.0+rc20 | Alter und neuer Durchlauf über denselben Snapshot von C: (319.893 Einträge) | ✅ Reihenfolge und Angaben gleich, 40 statt 121 Sekunden |
| 28.12.2026 | nach 0.8.0+rc20 | Vollbackup desselben Rechners mit eingeschaltetem Defender | ❌ Kaum Gewinn: 71 bis 76 MB/s, mit 32 statt 8 Lesern auch nur 87. Der Virenscanner liest jede Datei mit und braucht mehr Rechenzeit als das Backup |
| 28.12.2026 | nach 0.8.0+rc20 | Rettungssystem mit Kernel 7.3.8: ISO unter UEFI, mit Secure Boot und im alten BIOS, dasselbe über das Netz | ✅ Alle sechs Wege |
| 28.12.2026 | nach 0.8.0+rc20 | Damit Linux (altes BIOS) und Windows 11 (Secure Boot) gesichert, zurückgespielt und gestartet | ✅ |
| 28.12.2026 | nach 0.8.0+rc20 | Windows 11 eines Rechners ohne PS/2 auf ESXi 7.0 U3, Bedienung über die Webkonsole ohne VMware Tools | ✅ Maus und Tastatur gehen, seit die VM einen USB-Controller bekommt. ❌ Gegenprobe ohne ihn: Die Tastatur geht, die Maus nicht |
| 28.12.2026 | nach 0.8.0+rc20 | Dateien direkt aus dem Snapshot von NTFS lesen: Angaben, Rechte und Inhalt von über 150.000 Einträgen (Windows Server 2025, 36 GB) mit dem verglichen, was Windows dazu liefert | ✅ Byte für Byte gleich. Rund 220 Dateien liest weiter Windows, etwa mit Lücken, NTFS-Komprimierung oder Objektkennung |
| 28.12.2026 | nach 0.8.0+rc20 | Dasselbe mit Sonderfällen: von Windows gepackt (XPRESS, LZX), 60 Datenströme, über 4.000 Bruchstücke, 21 feste Verknüpfungen, 150 Rechteeinträge, Symlinks, Junctions, lange Pfade | ✅ Alle gleich |
| 28.12.2026 | nach 0.8.0+rc20 | Dasselbe mit vier Snapshots, während vier Programme ständig Dateien ändern | ✅ Alle gleich |
| 28.12.2026 | nach 0.8.0+rc20 | Vollbackup dieses Rechners (39,7 GiB) mit eingeschaltetem Defender, alter und neuer Agent im Wechsel | ✅ In leeren Speicher 3:52 statt 6:27 Minuten. Sind die Daten schon auf dem Server: 67 bis 72 statt 240 Sekunden |
| 28.12.2026 | nach 0.8.0+rc20 | Inkrementelles Backup dieses Rechners | ✅ 19 bis 20 statt 45 bis 51 Sekunden. Nach dem Wechsel vom alten Agent überträgt der neue nur, was sich geändert hat |
| 28.12.2026 | nach 0.8.0+rc20 | Direkt gelesenes Backup mit dem Rettungssystem zurückgespielt, daraus offline neu gesichert, dann gestartet | ✅ Windows startet, Dateisystem ohne Befund, Prüfsummen von über 130.000 Dateien gleich. Das Offline-Backup übertrug 43 MiB von 40,8 GiB neu. ❌ Dateien mit alter NTFS-Komprimierung liegen danach unkomprimiert da |
| 28.12.2026 | nach 0.8.0+rc21 | Nächtliche Prüfung: wartet auf laufende Aufträge, liest danach jedes fällige Pack einmal, ältere Backups bekommen ihre Kurzprüfung nach | ✅ im Servertest |
| 28.12.2026 | nach 0.8.0+rc21 | Am Host gelöschte VM ohne Backup | ✅ verschwindet sofort aus der Liste und zählt nicht als offline |
| 28.12.2026 | nach 0.8.0+rc21 | Hyper-V: Agent beim Schreiben der Platte hart beendet | ✅ nach dem Neustart Platte gelöst, Ordner weg |
| 28.12.2026 | nach 0.8.0+rc21 | Hyper-V: Host während der Wiederherstellung eines Systems hart zurückgesetzt | ✅ drei Sekunden nach dem Start des Agents VM, Platten und Ordner weg |
| 28.12.2026 | nach 0.8.0+rc21 | Hyper-V: Neustart mit fertiger VM und falschem Eintrag in der Liste | ✅ VM bleibt unberührt |
| 28.12.2026 | nach 0.8.0+rc21 | ESXi 7.0.3: wie viel er für 1 GiB auf eine mitwachsende Platte schreibt, sieben Muster | 2 GiB beim ersten Schreiben, 1 GiB beim Überschreiben. Aus der VM nicht zu umgehen |
| 28.12.2026 | nach 0.8.0+rc21 | Notiz zum Backup beim Starten und im Nachhinein | ✅ in Server- und Oberflächentest, Anzeige im Rettungssystem noch nicht am Gerät geprüft |
| 28.12.2026 | nach 0.8.0+rc21 | Backups und Systeme über den Spaltenkopf sortieren (Name, Zeitpunkt, Größe) | ✅ im Oberflächen- und Servertest, Abschnitte bleiben stehen |
| 28.12.2026 | nach 0.8.0+rc22 | Installationsbefehl für Linux in sh, bash, zsh und fish | ✅ mit nachgebildetem Download, davor brach fish ab |
| 28.12.2026 | 0.8.0+rc22 | Systemabbild eines Laptops mit CachyOS (btrfs mit Subvolumes, `/boot` auf der EFI-Partition), echte Hardware | ❌ Backup läuft durch, aber `/home`, `/root` und `/srv` fehlen darin (nur im Protokoll genannt), der Kernel wird nicht erkannt. Zurückspielen nicht geprüft |
| 28.12.2026 | nach 0.8.0+rc22 | Hinweis auf gleiche Windows-SID schließen, in den Details beider Systeme bleibt er | ✅ im Oberflächen- und Servertest |
| 28.12.2026 | nach 0.8.0+rc22 | `pvetest.py` mit Ceph (ein Knoten, verschachtelter Proxmox VE 9.3), mit und ohne KRBD: laufende und ausgeschaltete VM auf Ceph sichern und dorthin zurückspielen, auch zwischen LVM-Thin und Ceph, Starttest, Abbruch | ✅ Platten gleich, nichts bleibt eingebunden |
| 28.12.2026 | nach 0.8.0+rc22 | Systemabbild (Linux, UEFI) als neue VM auf Ceph, mit und ohne KRBD, danach im Betrieb auf sich selbst zurückgespielt | ✅ Inhalt gleich, keine Fehler im Gast |
| 28.12.2026 | nach 0.8.0+rc22 | `vmtest.py`: VM zieht im Cluster um (Proxmox und Hyper-V, nachgebildete Hosts), auch nach Ausfall eines Hosts und wieder zurück | ✅ Auftrag, Starttest und Backups gehen mit, leere Hosts bekommen keinen Auftrag. Umzug in einem echten Cluster ⏳ |
| 28.12.2026 | nach 0.8.0+rc22 | `installtest.py`: Agent erneut installieren am selben Server, nach neuem Zertifikat und an einem neu aufgesetzten Server mit gleicher Adresse (Linux) | ✅ behält den Zugang oder meldet sich neu an |
| 29.12.2026 | nach 0.8.0+rc24 | `esxausfalltest.py`: ESXi 7.0 U3 ohne Agent verliert das Netz und bekommt es wieder | ❌ Er blieb bis dahin „online“, weil schon die Nachfrage des Servers zählte. Behoben, danach ✅ nach gut drei Minuten offline, nach gut einer Minute wieder online |
| 29.12.2026 | nach 0.8.0+rc23 | `umzugtest.py`: VM wechselt zwischen zwei ESXi-Hosts 7.0 U3 ohne vCenter (mit derselben Kennung neu angelegt statt vMotion) | ✅ nach gut einer Minute erkannt, derselbe Auftrag sichert am neuen Host weiter |
| 29.12.2026 | nach 0.8.0+rc23 | `vmtest.py`: dasselbe mit nachgebildeten ESXi-Hosts, mit und ohne vCenter, auch nach Ausfall eines Hosts | ✅ echtes vMotion siehe [oben](#quer-zwischen-den-hosts) |
| 27.12.2026 | nach 0.8.0+rc18 | Dasselbe Backup mit dem neuen Rettungssystem auf ESXi, Platte auf NFS | ✅ C: in 20:41 Minuten, Windows startet |
| 27.12.2026 | nach 0.8.0+rc18 | Ordner mit 32.784 Einträgen mit `ntfs-3g` nachgebaut, in zwei Fassungen, die `chkdsk` beanstandet | ✅ nach der Korrektur beide ohne Befund, je Abbild ein geändertes Byte |
| 27.12.2026 | nach 0.8.0+rc18 | Windows 11 (13,1 GiB, 98.019 Dateien) auf NTFS im Arbeitsspeicher zurückgespielt, vorher und nachher | ✅ 49,9 → 33,8 Sekunden. Inhalt, Rechte, Zeiten und Attribute von rund 8.500 Einträgen gleich. Für `WinSxS\Manifests` (25.000 Einträge) meldet `chkdsk` einen Indexfehler, auch bei der alten Fassung. Keine Datei betroffen, danach behoben |
| 27.12.2026 | nach 0.8.0+rc18 | Hyper-V: VM am Host gelöscht, sie steht als „Gelöscht“ in der Liste | ✅ nach 31 Sekunden, vorher bis zu 5 Minuten und dann ohne Hinweis verschwunden |
| 27.12.2026 | nach 0.8.0+rc18 | `kleintest.py`: 20.000 kleine Dateien über den Server | ✅ Backup 19.600, Wiederherstellung 4.900 Dateien je Sekunde |
| 27.12.2026 | nach 0.8.0+rc16 | `pausetest.py`, `servertest.py`, `vmtest.py` mit dem gebündelten Hochladen: Anhalten und Bandbreite wirken weiter | ✅ |
| 27.12.2026 | nach 0.8.0+rc16 | Hyper-V (Server 2025, 8 GB): Größte VM, die startet, gegen den Zähler von Hyper-V gemessen. Windows nennt 6523 MB frei, Hyper-V 5294 MB, die Grenze liegt bei 5292 MB | ✅ Der Dialog richtet sich nach dem Zähler |
| 27.12.2026 | nach 0.8.0+rc16 | Bereinigung ohne sechs Stunden Wartezeit: `servertest.py`, dazu `dauertest.py` 5 Minuten mit 112 Backups, 53 Rückspielungen und 11 harten Abstürzen | ✅ jede Datei gleich, gelöschte Daten sofort frei |
| 27.12.2026 | nach 0.8.0+rc16 | Hyper-V (Server 2025, 8 GB): Systemabbild mit 14,8 GiB als neue VM auf ein gewähltes zweites Laufwerk, 4 GB Arbeitsspeicher | ❌ mit einem WinPE-Medium vom 13.12.: Es kennt die eigene Kennung für die neue VM nicht. ❌ mit dem Stand vom Tag: Der Agent startete in WinPE nicht, weil dort eine Bibliothek fehlt. Behoben, der Bau prüft das jetzt. Danach ✅ in 7 Minuten, Windows startet, der Agent meldet sich als eigener Rechner. 8 GB lehnt der Server vorher ab |
| 27.12.2026 | 0.8.0+rc15 | Server auf echter Hardware (Ubuntu 26.04, zwei HDDs, eine SSD): Update von rc14 mit vorhandenen Backups. In einem getrennten Testserver: SMART-Werte und Auslastung der Platten, Backup und Wiederherstellung von 3 GB, iSCSI übers Netz mit Anmeldung und nach Neustart, `pausetest.py` | ✅ Inhalt jedes Mal gleich |
| 27.12.2026 | nach 0.8.0+rc14 | `iscsitest.py`: iSCSI-Laufwerk als Speicherziel, das NAS spielt der Linux-Kern. Mit und ohne Anmeldung, falsches Passwort, einrichten, sichern, zurückspielen, Neustart des Servers, NAS 20 Sekunden weg mitten im Backup, Speicherziel entfernen und mit Daten wieder einbinden | ✅ ❌ Laufwerke mit großer bevorzugter Blockgröße ließen sich zuerst nicht aufteilen, behoben. Ein echtes NAS fehlt noch |
| 27.12.2026 | nach 0.8.0+rc14 | `pausetest.py`: Backup, Wiederherstellung, Prüfung und Umzug angehalten, gebremst und fortgesetzt | ✅ Inhalt gleich |
| 27.12.2026 | nach 0.8.0+rc14 | `netztest.py`: Agent an ein echtes Windows mit selbst erstelltem WinRM-Zertifikat verteilt, nur Port 5986 offen. Ohne die neue Option abgelehnt, mit ihr installiert und wieder entfernt | ✅ |
| 27.12.2026 | nach 0.8.0+rc14 | `dateitest.py`, `vmtest.py`, `servertest.py` | ✅ |
| 26.12.2026 | nach 0.8.0+rc11 | `freigabetest.py`: SMB- und NFS-Freigaben direkt als Speicherziel, auf Ubuntu 26.04 minimal ohne Internet und Ubuntu 24.04, beide ohne `cifs-utils` und `nfs-common`. SMB 3.1.1, NFS 4.2 und NFS 3: falsche Eingaben, sichern, prüfen, zurückspielen, NAS weg und wieder da, neues Passwort. Dazu ein echter Neustart des Servers | ✅ |
| 26.12.2026 | nach 0.8.0+rc11 | Rettungssystem für Windows mit den Treibern von Microsoft gebaut und in einer VM gestartet. Ohne passenden Netzwerktreiber holt es ihn aus dem installierten Windows und bekommt eine Adresse | ✅ |
| ⏳ | | Dasselbe auf einem echten PC, dessen Netzwerkkarte WinPE nicht kennt | ⏳ |
| 27.12.2026 | nach 0.8.0+rc12 | `updatetest.py` und `praxistest.py` mit fertigen Paketen auf Ubuntu 24.04: Update über die Weboberfläche von rc12, das Paket ist mit dem Rettungssystem jetzt 197 MB groß | ✅ 17 Sekunden |
| 26.12.2026 | nach 0.8.0+rc11 | `plattentest.py`: XFS und Btrfs einzeln und im RAID, mit Neustart, auf Ubuntu 24.04 und 26.04 | ✅ |
| 26.12.2026 | nach 0.8.0+rc11 | `plattentest.py`: Festplatten im Server auf Ubuntu 24.04 und 26.04 minimal ohne `mdadm` und `smartctl`. Einzelne Platte, RAID 1, 5, 6 und 10, SMART-Werte, Platte fällt aus, Neustart ohne sie, Ersatzplatte, RAID mit Daten wieder aufnehmen. Systemplatte und vertauschte Platten abgelehnt | ✅ |
| 26.12.2026 | nach 0.8.0+rc11 | Speicherziel in einem Ordner mit Backups eines anderen Bastion-Servers | ❌ Dessen Blöcke galten als schon gesichert, das Backup ließ sich nicht zurückspielen. Behoben: Bastion lehnt den Ordner ab, ✅ |
| 26.12.2026 | nach 0.8.0+rc11 | Dienst beenden, während ein NAS eingefroren ist | ❌ Dauerte 90 Sekunden und endete gewaltsam. Behoben, danach 30 Sekunden ✅. Ein zweites NAS blieb dabei die ganze Zeit nutzbar |
| 25.12.2026 | 0.8.0+rc7 | „Mit Befehl installieren“ auf einem Server, der noch mit einer Go-Version eingerichtet wurde | ❌ „Could not parse key pair“, das ältere Format des Schlüssels fehlte. Behoben, danach ✅ mit `servertest.py` |
| 25.12.2026 | 0.8.0+rc8 (Vorstand) | Server-Update über die Weboberfläche, Ubuntu 24.04: fünf falsche Pakete abgelehnt, neue Version startet nicht und beschädigt die Datenbank, danach ein gutes Update (13 Sekunden) | ❌ Nach dem Rückweg überschrieb das nächste Update eigene Einstellungen in `/etc/default`. Behoben, danach ✅ mit `updatetest.py` |
| 26.12.2026 | 0.8.0+rc9 (Vorstand) | Oberfläche: Übersicht mit Auslastung und Bare Metal, „Zu erledigen“ in der Verwaltung, Hardware und belegter Platz eines Systems, Fenster rollen; 17 Tests mit Beispieldaten, 26 mit nachgebildetem Server, `servertest.py` | ✅ |
| 26.12.2026 | 0.8.0+rc8 → rc9 | Server-Update über die Weboberfläche auf dem Testserver, vom Nutzer selbst hochgeladen und installiert, nach 27 Sekunden wieder erreichbar | ✅ |
| 26.12.2026 | nach 0.8.0+rc9 | Speicherort während der Prüfung nicht da: Prüfung scheitert, das Backup gilt nicht als fehlerhaft und kein Datenblock als beschädigt. Verlauf zeigt Wiederherstellungen mit Quelle, Ziel und Hardware (`servertest.py`, Einzeltests, Tests der Oberfläche) | ✅ |
| 26.12.2026 | 0.8.0+rc10 | Rettungssystem mit echten Starts (`rettungstest.py`, komplett), dabei Hinweis auf eine alte Version vor der Löschwarnung. Pakete unter Linux und Windows, Update von rc9 im Browser in 23 Sekunden | ✅ |
| 26.12.2026 | nach 0.8.0+rc10 | Windows-Rettungssystem auf einem PC ohne ADK gebaut: `bauen.cmd` lädt und installiert ADK und WinPE-Add-on selbst, nach 7 Minuten fertig | ✅ |
| 26.12.2026 | nach 0.8.0+rc10 | Rettungssystem (Windows und Linux) holt sich beim Start die neuere Fassung vom Server. Der Server hatte kein Internet. Ohne erreichbaren Server läuft es mit der eigenen weiter | ✅ |
| 26.12.2026 | nach 0.8.0+rc10 | Auftrag zur Wiederherstellung geht auf dem Weg zum Agent verloren: Er blieb hängen, einmal in drei Läufen | ❌ behoben, der Agent bekommt ihn jetzt noch einmal |
| 25.12.2026 | nach 0.8.0+rc6 | `sqltest.ps1`, alle Laufwerke im selben Moment eingefroren: zwei Datenbanken unter Last, bei einer liegt das Protokoll auf einem zweiten Laufwerk | ✅ zwei Backups anwendungskonsistent, alle Transaktionen vollständig, Datenbanken fehlerfrei |
| 25.12.2026 | nach 0.8.0+rc6 | Dasselbe, SQL Server bleibt mitten im Schreiben stehen | ✅ warnt nach 10 Minuten. Beide Datenbanken starten aus dem Backup, jede bestätigte Transaktion ist da |
| 25.12.2026 | nach 0.8.0+rc6 | `windowstest.ps1` und ein ganzes System (Windows Server 2025 mit SQL Server, 80,5 GiB) in eine Datei gesichert | ✅ alle Einträge gleich, Datei geprüft, kein Snapshot bleibt zurück |
| 25.12.2026 | nach 0.8.0+rc6 | `servertest.py`: Ein Dienst war beim Backup nicht bereit | ✅ Backup bleibt erhalten, eine Wiederholung nach einer halben Stunde, danach Schluss |
| 25.12.2026 | nach 0.8.0+rc6 | `sqltest.ps1` mit SQL Server 2022 Express auf Windows Server 2025, rund 4000 Transaktionen pro Sekunde: drei Backups zurückgespielt und als Datenbank angehängt | ✅ bis zu 225.238 Transaktionen, keine halb oder verloren, Datenbanken fehlerfrei |
| 25.12.2026 | nach 0.8.0+rc6 | Dasselbe, SQL Server antwortet nicht | ❌ Das Backup wartete endlos. Behoben, danach ✅ sichert nach 10 Minuten ohne SQL Server und warnt. |
| 25.12.2026 | nach 0.8.0+rc6 | Dasselbe, Daten und Protokoll einer Datenbank auf zwei Laufwerken | ❌ SQL Server macht bei keiner Datenbank mit, weil die Laufwerke nacheinander eingefroren werden. Bisher stand trotzdem „anwendungskonsistent“ im Protokoll, jetzt warnt das Backup. Behoben, siehe oben |
| 25.12.2026 | nach 0.8.0+rc5 | Neue Fassungen von `windows-sys`, `vite` und `lucide-react`: `windowstest.ps1` auf Windows Server 2025, `servertest.py`, `vmtest.py`, Tests der Oberfläche | ✅ |
| 25.12.2026 | 0.8.0+rc5 | Update eines Servers von rc3 mit 12 Backups auf einem NAS, danach des Agents über die Weboberfläche. Veröffentlichter Agent mit 120 Backups nachgemessen | ✅ alle Backups da, Seiten antworten in unter 0,1 Sekunden, Agent bleibt unter 1 MiB |
| 25.12.2026 | nach 0.8.0+rc4 | `dauertest.py` 6 Stunden: 7407 Backups, 3429 Rückspielungen, 740 Prüfungen, 680 harte Abstürze von Server oder Agent | ✅ jede Datei gleich. ❌ Der Linux-Agent wuchs ohne Neustart auf 801 MiB Arbeitsspeicher (C-Bibliothek von Zig 0.17, auch im Paket von 0.8.0+rc4) |
| 25.12.2026 | nach 0.8.0+rc4 | Dasselbe 50 Minuten mit Zig 0.15.2: 1036 Backups, 468 Rückspielungen, 95 Abstürze | ✅ Agent bleibt bei 1 MiB, jede Datei gleich |
| 25.12.2026 | nach 0.8.0+rc4 | `nastest.py`: NAS mit NFS mitten im Betrieb eingefroren | ❌ Übersicht und Speicherorte brauchten auf einem Testserver bis zu 82 Sekunden. Behoben, danach ✅ Antwort nach höchstens 3 Sekunden, lokale Backups laufen weiter, nach der Rückkehr alles gleich |
| 25.12.2026 | nach 0.8.0+rc4 | `windowstest.ps1` auf Windows Server 2025: Rechte, Ströme, Verweise, Löcher, lange Namen, benutzte Dateien, auch gegen den Go-Agent | ✅ |
| 25.12.2026 | nach 0.8.0+rc4 | `servertest.py`, `dateitest.py` und `vmtest.py`, auch gegen den Go-Server | ✅ |
| 25.12.2026 | nach 0.8.0+rc3 | `lasttest.py` mit 200 gespielten Geräten und 180 Tagen Verlauf (36.000 Vorgänge, Datenbank 77 MiB), alle Backups (je 2 MiB) auf einmal: jede Abfrage der Oberfläche in höchstens 79 ms, Server 136 MiB Arbeitsspeicher | ✅ Vorher 753 MiB: Der Server gab Speicher nicht zurück. Behoben |
| 25.12.2026 | nach 0.8.0+rc3 | Dasselbe mit 1000 Geräten (180.000 Vorgänge, Datenbank 386 MiB): jede Abfrage in höchstens 440 ms, 618 MiB Arbeitsspeicher | ✅ Vorher 3,7 GiB |
| 25.12.2026 | nach 0.8.0+rc3 | `servertest.py`, dazu Laptops: 5 Tage ohne Verbindung keine Meldung, nach 20 Tagen Warnung in Monitoring und E-Mail, wartendes Backup verfällt nicht und läuft beim Verbinden, Abbruch mitten im Backup zählt nicht als Fehler | ✅ |
| 25.12.2026 | nach 0.8.0+rc3 | `dateitest.py` und `vmtest.py`, auch gegen den Go-Server | ✅ |
| 24.12.2026 | 0.8.0+rc2 | `servertest.py`: Abstürze von Server und Agent mitten im Backup, beschädigter Block, Löschen mit Freigabe, Wechsel zum Go-Server und zurück | ✅ |
| 24.12.2026 | 0.8.0+rc2 | `dateitest.py`: blättern, herunterladen, Export und Import, verschieben, Server neu aufsetzen | ✅ |

## Frühere Versionen

Hier stehen die Ergebnisse im Einzelnen:

- [Quelle und Ziel bei VMs und Systemabbildern](WIEDERHERSTELLUNG.md#getestet-13122026-041hv14vm4) (Hyper-V, Cluster, Proxmox VE)
- [Proxmox VE](PROXMOX.md#getestet-13122026-041hv13pve1)
- [VMware ESXi](VMWARE.md)
- [0.6.0](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.6.0): SQL Server, Hyper-V-Cluster, PXE, Import aus Acronis, Störungen
- [0.7.0](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.7.0): Exportdateien ohne Netz, Active Directory, Explorer
- [0.8.0+rc1](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.8.0%2Brc1): Umstieg auf Rust

## Noch nicht geprüft

- BitLocker auf echter Hardware
- Windows mit dem Linux-Rettungssystem auf echter Hardware sichern und zurückspielen
- Windows Server mit dem Linux-Rettungssystem auf echter Hardware
- Automatische Erkennung eines Laptops auf echter Hardware
- Linux-Rettungssystem auf echter Hardware
- Backup einer VM auf echte Hardware zurückspielen
- Rückweg einer Exportdatei von Band
- Backup des vCenters zurückspielen
- vCenter mit einem Benutzer ohne volle Rechte
- Backup einer Windows-VM von einem Cluster-Volume und zurück darauf
- Hängender SQL Server während des Backups mit dem Stand von 0.9.0 (`sqltest.ps1`, Runde 3)
- Systemabbild von einem neu aufgesetzten Server zurückspielen
- Abgebrochener Auftrag eines Knotens, der nicht zurückkommt
- iSCSI mit einem echten NAS
- Hinweis auf zu wenig freien Speicher beim Wiederherstellen auf einem echten Proxmox-Host
- Dauerbetrieb über mehrere Wochen
