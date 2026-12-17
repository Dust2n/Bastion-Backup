import { h, api, dt, bytes, badge, field, card, fold, icon, confirmBox, onPage } from './lib.js';

const methods = {
  '@image': 'Systemabbild starten',
  '@check-image': 'Systemabbild prüfen',
  '@check-files': 'Datei-Backup prüfen',
  '@check-vm': 'VM-Backup des Hosts prüfen'
};

export async function machineTests(source, name, scopes, removed) {
  const keys = Object.keys(methods).filter(k => k in scopes);
  if (!keys.length) return card('Wiederherstellungstest', h('p', { class: 'muted' },
    removed ? 'Keine Sicherung vorhanden.' : 'Noch keine Sicherung vorhanden. Wähle oben „Jetzt sichern“. Für einen Starttest brauchst du ein Systemabbild.'));
  const targets = scopes['@image'] ? await api('GET', '/api/vm-targets') : [];
  const panels = await Promise.all(keys.map(k => bootTests(source, k, name, targets, scopes[k])));
  const selector = h('select', {}, keys.map(k => h('option', { value: k }, methods[k])));
  const body = h('div', {}, panels[0]);
  selector.addEventListener('change', () => body.replaceChildren(panels[selector.selectedIndex]));
  return card('Wiederherstellungstest', keys.length > 1 ? field('Testart', selector) : h('strong', {}, methods[keys[0]]), body);
}

export async function bootTests(source, vm, name, availableTargets, available = true) {
  const check = vm.startsWith('@check-');
  const image = vm === '@image';
  const details = check ? 'Bastion liest die neueste Sicherung vollständig und prüft die Prüfsummen. Es werden keine Dateien zurückgeschrieben und kein Betriebssystem gestartet.' +
    (vm === '@check-vm' ? ' Für einen Starttest öffne die jeweilige Gast-VM.' : '') :
    image ? 'Nur das Rettungsmedium benötigt ein Netz mit DHCP und Zugriff auf Bastion. Vor dem Systemstart entfernt Bastion alle Netzwerkkarten. Die Testkopie wird anschließend gelöscht.' :
    'Bastion startet die neueste VM-Sicherung ohne Netzwerkkarten und entfernt die Testkopie anschließend. Maximale Wartezeit auf die Gastantwort sind fünf Minuten.';
  const path = '/api/boot-tests';
  const [targets, data] = await Promise.all([availableTargets ?? api('GET', '/api/vm-targets'),
    api('GET', path + '?' + new URLSearchParams({ source, vm }))]);
  const rule = data.rule;
  const hosts = targets.filter(t => t.target.boot_test && t.online && (!image || t.target.image_boot_test));
  const names = ['Sonntag', 'Montag', 'Dienstag', 'Mittwoch', 'Donnerstag', 'Freitag', 'Samstag'];
  const schedule = rule ? (rule.day === -1 ? 'Täglich' : names[rule.day]) + ' um ' + rule.clock + ' ' + data.zone + ' · ' +
    (check ? 'Bastion-Server' : targets.find(t => t.agent_id === rule.target)?.hostname || 'Ziel nicht verfügbar') + (rule.storage ? ' · ' + rule.storage : '')  + (rule.recovery_switch ? ' · ' + rule.recovery_switch : '') : check ? 'Keine automatische Prüfung geplant' : 'Kein automatischer Starttest geplant';
  const target = h('select', { required: true }, h('option', { value: '' }, 'Testhost auswählen'),
    hosts.map(t => h('option', { value: t.agent_id, selected: rule?.target === t.agent_id }, t.hostname + ' · ' + (t.target.kind === 'proxmox' ? 'Proxmox' : 'Hyper-V'))));
  const network = h('select', { required: true });
  const disk = h('div');
  const storage = h('select');
  const info = h('p', { class: 'small muted' });
  const update = () => {
    const host = hosts.find(t => t.agent_id === target.value);
    const pve = host?.target.kind === 'proxmox';
    storage.replaceChildren(...(host?.target.storages || []).map(s =>
      h('option', { value: s.name, selected: rule?.storage === s.name }, s.name + ' · ' + bytes(s.free) + ' frei')));
    const nets = pve ? host?.target.bridges : host?.target.switches;
    network.replaceChildren(h('option', { value: '' }, 'Rettungsnetz auswählen'), ...(nets || []).map(n =>
      h('option', { value: n, selected: n === rule?.recovery_switch }, n)));
    disk.replaceChildren();
    if (pve) disk.append(field('Testplatten', storage));
    info.textContent = host ? (pve ? 'Der QEMU-Gastagent im gesicherten Betriebssystem muss antworten.' :
      'Der Gast muss einen Hyper-V-Heartbeat liefern. Die Kopie bleibt lokal auf dem Host, ohne Clusterrolle.') : '';
  };
  target.addEventListener('change', update);
  update();
  const day = h('select', {}, ['Täglich', ...names].map((n, i) => h('option', { value: i - 1, selected: (rule?.day ?? 0) === i - 1 }, n)));
  const clock = h('input', { type: 'time', value: rule?.clock || '05:30' });
  const run = save => {
    const body = { source, vm, target: target.value, storage: storage.value, recovery_switch: image ? network.value : '', day: Number(day.value), clock: clock.value };
    if ((!check && !target.reportValidity()) || (image && !network.reportValidity()) || (save && (!clock.value || !clock.reportValidity()))) return;
    const when = save ? day.selectedOptions[0].textContent + ' um ' + body.clock + ' ' + data.zone : 'Einmalig';
    confirmBox(save ? 'Zeitplan speichern?' : check ? 'Daten prüfen?' : 'VM-Starttest ausführen?',
      when + ' · ' + name + ' · ' + (check ? methods[vm] : target.selectedOptions[0].textContent) + (image ? ' · ' + network.value : '') + '. ' + details,
      save ? 'Speichern' : 'Test starten', async () => {
        const result = await api(save ? 'PUT' : 'POST', path, body);
        if (!save) location.hash = '#/jobs/' + result.job_id;
      });
  };
  const last = h('div');
  const render = () => last.replaceChildren(...data.recent.map(j =>
    h('a', { class: 'issue', href: '#/jobs/' + j.id }, badge(j.status),
      h('span', {}, h('strong', {}, '#' + j.id + ' · ' + (j.hostname || name) + ' · ' + dt(j.created)),
        h('div', { class: 'small muted' }, j.message || 'Starttest eingeplant')), h('span', {}, 'Details ›'))));
  render();
  onPage('job', j => {
    const i = data.recent.findIndex(x => x.id === j.id);
    if (i !== -1) { data.recent[i] = j; render(); }
  });
  const panel = methods[vm] ? (...items) => h('div', {}, ...items) : (...items) => card('Isolierter VM-Starttest', ...items);
  return panel(
    h('div', { class: 'row-between' }, h('strong', {}, schedule), rule ? h('button', { class: 'btn small danger-o',
      onclick: () => confirmBox('Zeitplan entfernen?', 'Bereits gestartete Tests bleiben aktiv.', 'Entfernen', () => api('DELETE', path, { source, vm }), true) }, 'Zeitplan entfernen') : null),
    fold('Testablauf', h('p', { class: 'small muted' }, details)),
    !available ? h('p', { class: 'callout warn' }, 'Keine passende Sicherung vorhanden. Zuerst ein Backup erstellen.') : check || hosts.length ? h('div', {},
      check ? null : h('div', { class: 'form-grid' }, field('Testhost', target), disk, image ? field('Rettungsnetz', network) : null), info,
      h('button', { class: 'btn', onclick: () => run(false) }, icon('play'), 'Jetzt testen'),
      fold('Automatischen Test einrichten', h('div', { class: 'form-grid' }, field('Wiederholung', day), field('Serverzeit (' + data.zone + ')', clock)),
        h('button', { class: 'btn primary', onclick: () => run(true) }, 'Zeitplan speichern'))) :
      h('p', { class: 'callout warn' }, 'Kein geeigneter Testhost online. Aktualisiere den Bastion-Agent auf einem Hyper-V- oder Proxmox-Host.'),
    last);
}
