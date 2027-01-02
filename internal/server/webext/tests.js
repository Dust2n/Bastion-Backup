// Backups › Tests: Backups in einer abgeschotteten VM starten
// oder vollständig lesen, einmalig oder nach Zeitplan.
import { h, api, state, note, field, options, jobState, openJob, table, button, dialog, confirm, toast } from './ui.js';
import { bytes, when, days, scheduleText, testKind, isCheck, testHosts, networks, hypervisor } from './logic.js';

const explain = (vm) => isCheck(vm)
  ? 'Der Server liest das neueste Backup vollständig und vergleicht die Prüfsummen. Es wird nichts zurückgeschrieben und kein System gestartet.'
  : vm === '@image'
    ? 'Die Testkopie startet zuerst das Rettungssystem. Dafür braucht sie ein Netz mit DHCP und Zugang zum Backup-Server. Vor dem Start des Betriebssystems entfernt Bastion alle Netzwerkkarten, danach wird die Kopie gelöscht.'
    : 'Das neueste Backup startet ohne Netzwerkkarten auf dem Testhost. Bastion wartet bis zu fünf Minuten auf eine Antwort des Gastsystems und löscht die Kopie danach.';

async function open(t, zone, targets, reload) {
  const path = 'boot-tests';
  const data = await api(path + '?' + new URLSearchParams({ source: t.source, vm: t.vm }));
  const rule = data.rule;
  const check = isCheck(t.vm);
  const image = t.vm === '@image';
  const hosts = testHosts(targets, t.vm);
  const body = [h('p', {}, explain(t.vm))];

  if (!t.available) body.push(note('warn', 'Kein passendes Backup vorhanden.'));
  else if (!check && !hosts.length) body.push(note('warn', 'Kein Hyper-V- oder Proxmox-Host mit aktuellem Agent online.'));
  else {
    const host = h('select', { name: 'target', required: true }, options([['', 'Bitte wählen'], ...hosts.map((x) => [x.agent_id, x.hostname + ' · ' + hypervisor(x.target.kind)])], rule?.target ?? (hosts.length === 1 ? hosts[0] : hosts.find((x) => x.agent_id === t.source))?.agent_id));
    const net = h('select', { name: 'recovery_switch', required: true });
    const vlan = h('input', { type: 'number', name: 'recovery_vlan', min: 1, max: 4094, placeholder: 'keins', value: rule?.recovery_vlan || '' });
    const storage = h('select', { name: 'storage' });
    const storageField = field('Speicher für die Testkopie', storage);
    const hint = h('p');
    const sync = () => {
      const target = hosts.find((x) => x.agent_id === host.value)?.target;
      const nets = networks(target);
      net.replaceChildren(...options([['', 'Bitte wählen'], ...nets.map((n) => [n, n])], rule?.recovery_switch || (nets.length === 1 ? nets[0] : '')));
      storage.replaceChildren(...options((target?.storages || []).map((s) => [s.name, `${s.name} (${bytes(s.free)} frei)`]), rule?.storage));
      storageField.hidden = !['proxmox', 'vmware'].includes(target?.kind);
      hint.hidden = !target;
      hint.textContent = !target ? '' : target.kind === 'proxmox' ? 'Im gesicherten System muss der QEMU-Gastagent laufen.' : target.kind === 'vmware' ? 'Im gesicherten System müssen die VMware Tools laufen.' : 'Das gesicherte System muss den Hyper-V-Heartbeat liefern. Windows und aktuelle Linux-Systeme tun das ohne Zutun.';
    };
    host.onchange = sync;
    sync();
    const day = h('select', { name: 'day' }, options([[-1, 'Täglich'], ...days.map((d, i) => [i, d])], rule?.day ?? 0));
    const clock = h('input', { type: 'time', name: 'clock', required: true, value: rule?.clock || '05:30' });
    const error = h('div', { class: 'ext-error' });
    const target = h('form', { onsubmit: (e) => e.preventDefault() }, check ? null : [field('Testhost', host), storageField, image ? field('Netz für das Rettungssystem', net) : null, image ? field('VLAN dieses Netzes', vlan) : null, hint]);
    const run = async (method, el) => {
      error.replaceChildren();
      if (!target.reportValidity() || (method === 'PUT' && !clock.reportValidity())) return;
      const request = { source: t.source, vm: t.vm, target: check ? '' : host.value, storage: check ? '' : storage.value, recovery_switch: image ? net.value : '', recovery_vlan: image ? Number(vlan.value) : 0, day: Number(day.value), clock: clock.value };
      try {
        const r = await api(path, method, request);
        d.close();
        if (method === 'POST') openJob(r.job_id); else toast('Zeitplan gespeichert');
        reload();
      } catch (e) { error.replaceChildren(note('bad', e.message)); }
    };
    body.push(target, error, h('div', { class: 'actions left' }, button('Jetzt testen', (el) => run('POST', el), 'primary')),
      h('h4', {}, 'Zeitplan'),
      h('div', { class: 'form' }, h('div', { class: 'grid' }, field('Wiederholung', day), field(`Uhrzeit (${zone})`, clock)),
        h('div', { class: 'actions left' }, button(rule ? 'Zeitplan ändern' : 'Zeitplan anlegen', (el) => run('PUT', el)),
          rule ? remove() : null)));
  }
  if (rule && (!t.available || (!check && !hosts.length))) body.push(h('div', { class: 'actions left' }, remove()));
  function remove() {
    return button('Zeitplan entfernen', () => confirm('Zeitplan entfernen', 'Es laufen keine automatischen Tests mehr. Ein bereits gestarteter Test läuft weiter.', 'Entfernen', async () => {
      await api(path, 'DELETE', { source: t.source, vm: t.vm });
      d.close();
      reload();
    }, true), 'danger');
  }
  body.push(h('h4', {}, 'Letzte Tests'), data.recent?.length
    ? h('ul', { class: 'rows' }, data.recent.map((j) => h('li', {}, h('span', {}, when(j.created), h('small', {}, j.message || '')),
      h('span', { class: 'inline' }, jobState(j.status), button('Öffnen', () => { d.close(); openJob(j.id); })))))
    : h('p', {}, 'Noch kein Test'));
  const d = dialog(t.name + ' · ' + testKind(t.vm), body, { side: true });
}

export async function testsPage(el, ctx) {
  let data;
  let targets = [];
  const search = h('input', { type: 'search', placeholder: 'System suchen', 'aria-label': 'System suchen' });
  const kind = h('select', { 'aria-label': 'Art des Tests' }, options([['', 'Alle Tests'], ['boot', 'Starttests'], ['check', 'Datenprüfungen'], ['plan', 'Mit Zeitplan'], ['failed', 'Fehlgeschlagen']]));
  const list = h('div', { class: 'scroll' });
  const render = () => {
    const q = search.value.trim().toLowerCase();
    const shown = data.tests.filter((t) => (!q || (t.name + ' ' + t.host).toLowerCase().includes(q)) &&
      (!kind.value || (kind.value === 'boot' ? !isCheck(t.vm) : kind.value === 'check' ? isCheck(t.vm) : kind.value === 'plan' ? t.rule : t.last?.status === 'failed')));
    list.replaceChildren(table([
      ['System', (t) => h('div', { class: 'two' }, h('b', {}, t.name), h('small', {}, t.name === t.host ? '' : 'VM auf ' + t.host))],
      ['Test', (t) => testKind(t.vm)],
      ['Zeitplan', (t) => scheduleText(t.rule)],
      ['Letzter Test', (t) => t.last ? h('div', { class: 'two' }, h('button', { type: 'button', onclick: () => openJob(t.last.id) }, jobState(t.last.status, '', t.last.message)), h('small', {}, when(t.last.finished || t.last.created))) : state('off', 'Noch nie')],
      ['', (t) => h('div', { class: 'inline' }, button('Testen', () => open(t, data.zone, targets, load)))],
    ], shown, data.tests.length ? 'Kein Test passt zu dieser Auswahl.' : 'Sobald ein Backup vorhanden ist, lässt es sich hier testen.'));
  };
  const load = async () => {
    [data, targets] = await Promise.all([api('boot-tests/list'), api('vm-targets')]);
    render();
  };
  search.oninput = render;
  kind.onchange = render;
  await load();
  el.append(h('div', { class: 'card' }, h('div', { class: 'tools' }, search, kind), list));
  ctx.on(['job'], (j) => { if (!j || ['test_vm', 'verify', 'backup'].includes(j.type)) load().catch(() => {}); });
}
