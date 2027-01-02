# VMware ESXi: VMs sichern und zurückspielen

Auf einem ESXi-Host wird nichts installiert. Der Bastion-Server verbindet sich über
die vSphere-API selbst mit ihm. Der Host erscheint in Bastion als eigene Maschine mit
seinen VMs, Plänen und Backups, wie ein Hyper-V- oder Proxmox-Host.

Ein vCenter erscheint unter „Systeme“ als Cluster mit seinen ESXi-Hosts und deren
VMs. Hosts ohne Cluster stehen unter dem Namen des vCenters. Dessen Menü steht in der
Überschrift. Die Hilfs-VMs `vCLS-…`, die vCenter in jedem Cluster selbst anlegt und
verwaltet, lässt Bastion weg.

## Einrichten

**Systeme → System hinzufügen → VMware ESXi**: Adresse (ESXi oder vCenter), Benutzer
und Passwort. Der Server braucht HTTPS (Port 443) zum Host. Bei einem vCenter gilt das
auch für jeden ESXi-Host, denn die Platten laufender VMs liefert der Host selbst aus.
Der Server muss deshalb die Namen auflösen können, unter denen die Hosts im vCenter
stehen. Ihre Zertifikate nennt das vCenter, zu bestätigen ist nur dessen eigenes.

- Beim ersten Verbinden liest der Server nur das Zertifikat des Hosts. Unter
  „Systeme“ steht dann dessen SHA-256-Fingerabdruck zur Bestätigung. Vorher geht
  das Passwort nicht hinaus. Zum Vergleich auf dem Host:
  `openssl x509 -in /etc/vmware/ssl/rui.crt -noout -fingerprint -sha256`
- Wechselt das Zertifikat, bricht die Verbindung ab, bis es zurückgesetzt und neu
  bestätigt wird: im Menü des Hosts **Verbindung ändern**, dort „Zertifikat des
  Hosts wurde erneuert“. Auch Passwort und Adresse stehen dort.
- Das Passwort wird verschlüsselt gespeichert.
- Der Host braucht eine Lizenz mit freigeschalteter API. Mit der kostenlosen
  ESXi-Lizenz ist die API nur lesbar, dann gehen weder Snapshots noch neue VMs. Die
  60-Tage-Testlizenz nach der Installation genügt für Tests.

**Erreicht der Server den Host nicht**, übernimmt ein Agent im selben Netz: unter
„Verbindung über“ statt des Backup-Servers diesen Agent wählen. Er bekommt das Passwort
nur mit dem Auftrag. Ist er offline, ist es der Host auch. Bisher eingerichtete Hosts
laufen so weiter und lassen sich unter **Verbindung ändern** umstellen.

## Sichern

Die VMs in einem [Backup-Auftrag](../wiki.md#6-backup-aufträge) auswählen oder „Backup starten“ im Menü einer VM.

- **Laufende VM:** VMware-Snapshot ohne Arbeitsspeicher. Laufen die VMware Tools,
  werden die Dateisysteme im Gast stillgelegt (Windows: VSS), das Backup ist dann
  **anwendungskonsistent**, sonst absturzkonsistent.
  ESXi gibt die Platten einer laufenden VM nicht direkt heraus, und ein einzelner
  Host kann keinen Snapshot exportieren. Deshalb legt Bastion für die Dauer des
  Lesens eine ausgeschaltete **Hilfs-VM** `bastion-helper-…` an. Sie bekommt die
  eingefrorenen Platten des Snapshots, ohne Kopie, und wird über NFC exportiert,
  komprimiert und nur mit den belegten Bereichen. Danach wird die Hilfs-VM nur
  abgemeldet, nie gelöscht, damit die Platten des Originals bleiben. Zuletzt wird
  der Snapshot gelöscht. Die Hilfs-VM nicht starten, sie erscheint in Bastion nicht
  als eigene VM.
  Bricht die Verbindung ab, fordert Bastion die Platte neu an und überspringt, was
  schon gelesen ist.
  Ist keine Hilfs-VM möglich, kopiert der Host jede Platte thin nach
  `[Datastore] bastion-tmp/` (wie `vmkfstools -i`), löscht den Snapshot und Bastion
  liest die Kopie. Dafür muss auf dem Datastore Platz sein (belegte Daten plus 5 %
  Reserve).
- **Ausgeschaltete VM:** Snapshot und direktes Lesen der Platten, ohne Kopie. Das
  ist der schnelle Weg für den letzten Lauf vor einem Umzug.
- **Changed Block Tracking** wird beim ersten Backup eingeschaltet. Gelesen werden
  nur die belegten Bereiche einer Platte.
- **NFS-Datastore:** Dort nennt der Host die belegten Bereiche nicht
  und liest auch die leeren. Übertragen werden sie nicht, das Backup dauert aber länger.
- Nicht unterstützt: VMs mit eigenen Snapshots (vorher löschen), unabhängige Platten
  und physische RDMs (werden ausgelassen und im Backup vermerkt), vSAN und vVols.
- Reste eines abgebrochenen Backups (Hilfs-VMs, `bastion-*`-Snapshots und Kopien
  in `bastion-tmp`) werden vor dem nächsten Backup der VM entfernt.

## Umzug auf einen anderen ESXi-Host

Sind beide Hosts einzeln eingebunden, erkennt Bastion die VM an ihrer Kennung
(`uuid.bios`): Auftrag, Starttest und Backups gehen mit. Fällt ein Host aus und
läuft die VM woanders weiter, gilt das nur, wenn dasselbe vCenter beide verwaltet.
Bei einem eingebundenen vCenter ändert ein Umzug nichts.

## Zurückspielen auf ESXi

Der Host ist ein Ziel wie Hyper-V und Proxmox, für VMs und für Systemabbilder. Was
woher wohin geht und wie die neue VM aussieht, steht unter
[VMs und Systemabbilder wiederherstellen](WIEDERHERSTELLUNG.md).

Bei einem vCenter steht jeder seiner ESXi-Hosts als Ziel zur Auswahl. Der Benutzer
braucht dafür im vCenter das Recht, VMs anzulegen. Nicht zur Auswahl stehen Portgruppen
verteilter Switches. Starttests gehen nur mit einem einzeln eingebundenen Host.

## Umziehen nach Hyper-V

1. Die VM regelmäßig sichern, solange sie auf ESXi läuft.
2. Zum Umstellungszeitpunkt die VM im Gast herunterfahren und noch einmal sichern.
   Ausgeschaltet geht das schnell, und es ist der letzte Stand.
3. Das Backup [als neue virtuelle Maschine](../wiki.md#virtuelle-maschine) wiederherstellen, auf dem Hyper-V-Host. UEFI-VMs werden Generation 2, BIOS-VMs
   Generation 1 (die Startplatte kommt an IDE 0:0). Mit „MAC-Adressen übernehmen“
   bekommt die VM über DHCP wieder dieselbe Adresse.
4. Nach dem Start die VMware Tools im Gast deinstallieren. Windows ab Server 2012 hat
   die Hyper-V-Treiber dabei.

Getestet mit ESXi 7.0.3 (Build 21686933) und Windows Server 2022 (7,7 GB belegt,
Labor-HDD): laufend über die Hilfs-VM in 6,5 Minuten statt 11,5 mit Kopie,
ausgeschaltet in 4 Minuten.
- Die VM war UEFI mit LSI-SAS und e1000e.
- Sie lief auf Hyper-V Generation 2 mit derselben IP an, mit dem Stand vom Herunterfahren.
