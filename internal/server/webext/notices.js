// Hinweise über der Systemliste: neu installierte und geklonte Systeme.
import { h, api, note, button, confirm, toast } from './ui.js';
import { whenInText } from './logic.js';

const snapshots = (n) => n === 1 ? '1 Sicherung' : n + ' Sicherungen';

function text(n) {
  if (n.kind === 'replaces') {
    return [h('b', {}, n.hostname), ` wurde vermutlich neu installiert. Der bisherige Eintrag (zuletzt online: ${whenInText(n.other.last_seen)}) hat ${snapshots(n.other.snapshots)}.`,
      h('div', { class: 'inline' }, button('Verlauf übernehmen', () => confirm('Verlauf übernehmen',
        `Sicherungen, Aufträge und Gruppe des bisherigen Eintrags von ${n.other.hostname} gehen auf den neuen Agent über. Der bisherige Eintrag wird entfernt. Nur übernehmen, wenn es dieselbe Maschine ist.`,
        'Übernehmen', async () => { await api(`agents/${n.id}/merge`, 'POST'); toast('Verlauf übernommen'); load(); })))];
  }
  if (n.kind === 'vmware_cert') {
    return ['Der VMware-Host ', h('b', {}, n.hostname), ` (${n.address}) zeigt dieses Zertifikat (SHA-256): `, h('code', {}, n.thumbprint.match(/../g).join(':').toUpperCase()),
      ' Bastion meldet sich erst nach der Bestätigung an. Zum Vergleich in der ESXi-Konsole: ', h('code', {}, 'openssl x509 -in /etc/vmware/ssl/rui.crt -noout -fingerprint -sha256'),
      h('div', { class: 'inline' }, button('Zertifikat bestätigen', async () => { await api(`vmware/${n.id}/confirm`, 'POST', { thumbprint: n.thumbprint }); toast('Zertifikat bestätigt, Bastion verbindet sich'); load(); }))];
  }
  if (n.kind === 'clone') {
    return [h('b', {}, n.hostname), ` ist ein Klon von ${n.other.hostname} und wird seit ${whenInText(n.time)} als eigenes System geführt.`, n.hardware ? ' ' + n.hardware : ''];
  }
  return [`Ein zweites Gerät${n.ips?.length ? ' (' + n.ips.join(', ') + ')' : ''} meldet sich mit der Kennung von `, h('b', {}, n.hostname),
    `, zuletzt ${whenInText(n.time)}. Aufträge für die Kopie sind gesperrt. Auf ihr den Agent neu installieren.`];
}

let box;
let loaded = 0;
async function load() {
  loaded = Date.now();
  let list;
  try { list = await api('identity-notices'); } catch { return; }
  box?.replaceChildren(...list.map((n) => note('warn', text(n))));
  if (box) box.hidden = !list.length;
}

export function notices(section) {
  if (box?.parentNode !== section) {
    box = h('div', { class: 'ext ext-notices', hidden: true });
    section.querySelector(':scope > h2').after(box);
    loaded = 0;
  }
  if (Date.now() - loaded > 60000) load();
}
