// Backups › Acronis-Import: Speicherorte mit .tibx-Archiven
// durchsuchen und einzelne Zeitpunkte als Backup oder neue VM übernehmen.
import { h, api, state, note, field, group, check, block, actions, grid, options, jobState, openJob, table, button, dialog, confirm, form, toast } from './ui.js';
import { explorer } from './explorer.js';
import { bytes, when, networks, volumesText, collectArchives, placeFor, distinct } from './logic.js';

const kinds = { full: 'Vollständig', incremental: 'Inkrementell', differential: 'Differenziell' };
const archiveEndings = ['tibx', 'tib'];
const archivePassword = (saved) => field('Archiv-Passwort', h('input', { type: 'password', name: 'archive_password', autocomplete: 'new-password', placeholder: saved ? 'Unverändert' : 'Nur bei verschlüsselten Archiven' }));
const hostname = (a, all) => distinct(a, all) + (a.online ? '' : ' (offline)');
const byName = (a, b) => (a.hostname || '').localeCompare(b.hostname || '', 'de');
const machines = (agents) => agents.filter((a) => !a.removed && !a.vm && !a.proxy).sort(byName);

function sourceDialog(s, readers, reload) {
  const reader = h('select', { name: 'agent_id', required: true }, options(readers.map((a) => [a.id, hostname(a, readers)]), s?.agent_id));
  const folder = explorer(reader, { pick: 'folder', endings: archiveEndings, missing: 'Hier liegen keine Archive. Unterordner werden mit durchsucht.', login: true, value: s?.path, username: s?.username, savedPassword: s?.has_password });
  const d = dialog(s ? 'Speicherort bearbeiten' : 'Speicherort hinzufügen', form([
    field('Gelesen von', reader, 'Windows-System mit Bastion-Agent und Acronis-Agent (Cyber Protect).'),
    group('Ordner mit den Archiven', folder.el),
    field('Name', h('input', { name: 'name', value: s?.name || '', placeholder: 'Leer = Pfad des Ordners' })),
    archivePassword(s?.has_archive_password),
  ], s ? 'Speichern' : 'Hinzufügen und durchsuchen', async (v) => {
    const [path] = folder.paths, { user, password } = folder.access();
    await api(s ? 'acronis/' + s.id : 'acronis', s ? 'PUT' : 'POST', { name: v.name, agent_id: v.agent_id, path, username: user, password, archive_password: v.archive_password });
    d.close();
    reload();
  }));
}

// Einzelnes Archiv oder VHDX-Dateien ohne Speicherort.
function fileDialog(agents, readers) {
  const mode = h('select', {}, options([['tibx', 'Acronis-Archiv (.tibx)'], ['vhdx', 'In VHDX umgewandeltes Backup']]));
  const reader = h('select', { name: 'agent_id', required: true }, options(readers.map((a) => [a.id, hostname(a, readers)])));
  const archive = explorer(reader, { pick: 'file', endings: archiveEndings, missing: 'In diesem Ordner liegt kein Archiv.', login: true });
  const tibx = h('div', { class: 'form' }, group('Archivdatei', archive.el, 'Übernommen wird der neueste Zeitpunkt.'), archivePassword());
  const vhdx = h('div');
  let files;
  const sync = () => {
    const t = mode.value === 'tibx';
    tibx.hidden = !t;
    vhdx.hidden = t;
    if (t || files) return;
    files = explorer(reader, { pick: 'files', endings: ['vhdx', 'vhd'], missing: 'In diesem Ordner liegt keine VHDX-Datei.' });
    vhdx.append(group('VHDX-Dateien', files.el, 'Alle Platten desselben Systems, Systemplatte zuerst auswählen.'));
  };
  mode.onchange = sync;
  sync();
  const name = h('input', { name: 'hostname', placeholder: 'Leer = Name aus dem Backup' });
  const nameField = field('Name', name);
  const target = h('select', { name: 'target', onchange: () => { nameField.hidden = !!target.value; } }, options([['', 'Neues System'], ...machines(agents).map((a) => [a.id, distinct(a, agents)])]));
  const d = dialog('Einzelne Datei importieren', form([
    field('Quelle', mode), field('Gelesen von', reader), tibx, vhdx,
    grid(field('Gehört zu', target), nameField),
    field('Zeitpunkt des Backups', h('input', { type: 'datetime-local', name: 'time' }), 'Leer = Zeitpunkt aus dem Archiv, bei VHDX jetzt.'),
  ], 'Importieren', async (v) => {
    const body = { agent_id: v.agent_id, target: v.target, hostname: v.target ? '' : v.hostname.trim(), source: 'Acronis', time: v.time ? Math.floor(new Date(v.time).getTime() / 1000) : 0 };
    if (mode.value === 'tibx') {
      const [path] = archive.paths, { user, password } = archive.access();
      Object.assign(body, { archive: path, share_user: user, share_password: password, archive_password: v.archive_password });
    } else body.files = files.paths;
    const r = await api('import', 'POST', body);
    d.close();
    if (r.job_id) openJob(r.job_id); else toast('Import gestartet');
  }));
}

function vmFields(name, targets) {
  const host = h('select', { name: 'vm_host' }, options(targets.map((t) => [t.agent_id, `${t.hostname} · ${t.target.kind === 'proxmox' ? 'Proxmox' : 'Hyper-V'}`])));
  const storage = h('select', { name: 'vm_storage' });
  const storageField = field('Speicher', storage);
  const recovery = h('select', { name: 'vm_recovery' });
  const network = h('select', { name: 'vm_network' });
  const sync = () => {
    const t = targets.find((x) => x.agent_id === host.value)?.target;
    const nets = networks(t);
    storageField.hidden = t?.kind !== 'proxmox';
    storage.replaceChildren(...options((t?.storages || []).map((s) => [s.name, `${s.name} (${bytes(s.free)} frei)`])));
    recovery.replaceChildren(...options([['', 'Bitte wählen'], ...nets.map((n) => [n, n])], nets.length === 1 ? nets[0] : ''));
    network.replaceChildren(...options([['', 'Nicht verbunden'], ...nets.map((n) => [n, n])]));
  };
  host.onchange = sync;
  sync();
  return { recovery, el: h('div', { class: 'form', hidden: true },
    grid(field('Host', host), field('Name der VM', h('input', { name: 'vm_name', value: name })),
      field('Prozessorkerne', h('input', { type: 'number', name: 'vm_cpus', min: 1, max: 64, value: 2 })), field('Arbeitsspeicher (GB)', h('input', { type: 'number', name: 'vm_memory', min: 1, max: 1024, value: 8 })),
      storageField),
    grid(field('Netz während der Wiederherstellung', recovery, 'Mit DHCP und Zugang zum Backup-Server.'), field('VLAN dieses Netzes', h('input', { type: 'number', name: 'vm_vlan', min: 1, max: 4094, placeholder: 'keins' })), field('Netz danach', network, 'Nicht verbinden, solange das Original läuft.')),
    check(h('input', { type: 'checkbox', name: 'vm_start', checked: true }), 'VM danach starten')) };
}

async function importDialog(e, agents) {
  const targets = (await api('vm-targets').catch(() => [])).filter((t) => t.online && t.target.image_vm);
  const done = new Set(e.done.map((i) => i.backup_id));
  const busy = new Set(e.active.map((i) => i.backup_id));
  const next = e.backups.find((b) => !done.has(b.id) && !busy.has(b.id)) || e.backups[0];
  const name = h('input', { name: 'hostname', required: true, value: e.name });
  const nameField = field('Name', name);
  const target = h('select', { name: 'target', onchange: () => { nameField.hidden = !!target.value; name.required = !target.value; } },
    options([['', 'Neues System'], ...machines(agents).map((a) => [a.id, distinct(a, agents) + (a.imported ? ' (importiert)' : '')])], e.target));
  nameField.hidden = !!target.value;
  name.required = !target.value;
  const vm = vmFields(e.name, targets);
  let asVM = false;
  const choice = (value, title, text, disabled) => h('button', { type: 'button', class: 'choice', disabled, 'aria-pressed': String(value === asVM), onclick: (ev) => {
    asVM = value;
    for (const b of ev.currentTarget.parentNode.children) b.setAttribute('aria-pressed', String(b === ev.currentTarget));
    vm.el.hidden = !asVM;
    vm.recovery.required = asVM;
  } }, h('b', {}, title), h('small', {}, text));
  const d = dialog(e.name + ' importieren', form([
    grid(field('Zeitpunkt', h('select', { name: 'backup_id' }, options(e.backups.map((b) => [b.id, `${when(b.time)} · ${kinds[b.type] || b.type || 'Backup'}${done.has(b.id) ? ' · schon importiert' : busy.has(b.id) ? ' · wird importiert' : ''}`, busy.has(b.id)]), next?.id))),
      e.places.length > 1 ? field('Lesen aus', h('select', { name: 'place' }, options(e.places.map((p, i) => [i, p.source.name + (p.source.agent_online ? '' : ' (offline)')]), 0))) : null),
    grid(field('Gehört zu', target, 'Läuft dort schon ein Bastion-Agent, das System auswählen.'), nameField),
    h('div', { class: 'ext-choice' }, choice(false, 'Als Backup', 'Steht danach bei den Backup-Ständen und lässt sich jederzeit wiederherstellen.'),
      choice(true, 'Als neue VM', targets.length ? 'Legt nach dem Import eine VM auf Hyper-V oder Proxmox an.' : 'Kein Hyper-V- oder Proxmox-Host online.', !targets.length)),
    vm.el,
  ], 'Importieren', async (v) => {
    const place = placeFor(e, Number(v.place || 0), v.backup_id);
    const body = { source_id: place.source.id, archive: place.archive.path, backup_id: v.backup_id, source: 'Acronis', target: v.target };
    if (!v.target) Object.assign(body, { new_entry: true, hostname: v.hostname.trim() });
    if (asVM) {
      if (!v.vm_name.trim()) throw new Error('Name der VM fehlt.');
      body.then_vm = { agent_id: v.vm_host, name: v.vm_name.trim(), cpus: Number(v.vm_cpus) || 2, memory_mib: Math.round((Number(v.vm_memory) || 8) * 1024), recovery_switch: v.vm_recovery, recovery_vlan: Number(v.vm_vlan) || 0, network: v.vm_network, start: v.vm_start };
      if (v.vm_storage) body.then_vm.storage = v.vm_storage;
    }
    const r = await api('import', 'POST', body);
    d.close();
    openJob(r.job_id);
  }), { wide: true });
}

function importState(e) {
  if (e.active.length) return jobState(e.active[0].status, e.active[0].status === 'queued' ? 'Wartet' : 'Wird importiert');
  if (e.failed) return jobState('failed', 'Import fehlgeschlagen', e.failed.message);
  if (e.done.length) return state('ok', e.done.length === 1 ? 'Importiert' : e.done.length + ' Zeitpunkte importiert');
  if (e.archive.error && !e.backups.length) return state('bad', 'Nicht lesbar', e.archive.error);
  return state('off', 'Nicht importiert');
}

export async function acronisPage(el, ctx) {
  let data;
  let agents;
  let readers;
  let entries;
  const search = h('input', { type: 'search', placeholder: 'System suchen', 'aria-label': 'System suchen' });
  const show = h('select', { 'aria-label': 'Anzeige' }, options([['', 'Alle Archive'], ['new', 'Nicht importiert'], ['done', 'Importiert']]));
  const list = h('div', { class: 'scroll' });
  const sources = h('div', { class: 'ext-scroll' });
  const renderList = () => {
    const q = search.value.trim().toLowerCase();
    const shown = entries.filter((e) => (!q || e.text.includes(q)) && (!show.value || (show.value === 'done') === !!(e.done.length || e.active.length)));
    const scanning = data.sources.some((s) => ['queued', 'running'].includes(s.scan_status));
    list.replaceChildren(table([
      ['System', (e) => h('div', { class: 'two' }, h('b', {}, e.name), h('small', {}, volumesText(e.archive)))],
      ['Neuester Zeitpunkt', (e) => h('div', { class: 'two' }, h('span', {}, when(e.backups[0]?.time)), h('small', {}, e.backups.length > 1 ? e.backups.length + ' Zeitpunkte' : ''))],
      ['Größe', (e) => e.archive.size ? bytes(e.archive.size) : '–'],
      ['Status', (e) => { const j = e.active[0] || e.failed; return h('div', { class: 'two' }, j ? h('button', { type: 'button', onclick: () => openJob(j.job_id) }, importState(e)) : importState(e), h('small', {}, e.targetHost && e.targetHost !== e.name ? 'Bei ' + e.targetHost : '')); }],
      ['', (e) => h('div', { class: 'inline' }, button('Importieren', () => importDialog(e, agents), '', { hidden: !e.backups.length }))],
    ], shown, entries.length ? 'Kein Archiv passt zu dieser Auswahl.' : scanning ? 'Die Speicherorte werden durchsucht …' : 'Keine Acronis-Archive gefunden.'));
  };
  const renderSources = () => sources.replaceChildren(table([
    ['Name', (s) => h('div', { class: 'two' }, h('b', {}, s.name), h('small', {}, s.path))],
    ['Gelesen von', (s) => state(s.agent_online ? 'ok' : 'off', s.agent_host || s.agent_id, s.agent_online ? 'Online' : 'Offline')],
    ['Letzte Suche', (s) => {
      if (['queued', 'running'].includes(s.scan_status)) return h('button', { type: 'button', onclick: () => openJob(s.scan_job) }, state('run', 'Wird durchsucht'));
      if (['failed', 'canceled'].includes(s.scan_status)) return h('div', { class: 'two' }, h('button', { type: 'button', onclick: () => openJob(s.scan_job) }, state('bad', 'Fehlgeschlagen')), h('small', {}, s.scan_message || ''));
      if (!s.catalog) return '–';
      const n = s.catalog.archives?.length || 0;
      return h('div', { class: 'two' }, h('span', {}, when(s.catalog.scanned || s.scanned)), h('small', { title: s.catalog.errors?.join('\n') }, (n === 1 ? '1 Archiv' : n + ' Archive') + (s.catalog.errors?.length ? `, ${s.catalog.errors.length} Ordner nicht lesbar` : '')));
    }],
    ['', (s) => h('div', { class: 'inline' },
      button('Durchsuchen', async () => { await api(`acronis/${s.id}/scan`, 'POST'); await load(); }),
      button('Bearbeiten', () => sourceDialog(s, readers, load)),
      button('Entfernen', () => confirm('Speicherort entfernen', `„${s.name}“ wird entfernt. Importierte Backups und die Acronis-Archive bleiben erhalten.`, 'Entfernen', async () => { await api('acronis/' + s.id, 'DELETE'); await load(); }, true), 'danger'))],
  ], data.sources, 'Noch kein Speicherort. Hinzufügen, wo Acronis die .tibx-Archive ablegt.'));
  const load = async () => {
    [data, agents] = await Promise.all([api('acronis'), api('agents')]);
    data.sources ||= [];
    readers = agents.filter((a) => a.os === 'windows' && !a.removed && !a.imported && !a.vm).sort(byName);
    entries = collectArchives(data.sources, data.imports || []);
    renderList();
    renderSources();
    archives.hidden = !data.sources.length;
    noReader.hidden = !!readers.length;
    add.disabled = single.disabled = !readers.length;
  };
  const add = button('Speicherort hinzufügen', () => sourceDialog(null, readers, load), 'primary');
  const single = button('Einzelne Datei importieren', () => fileDialog(agents, readers));
  const noReader = note('', 'Zum Lesen der Archive braucht es ein Windows-System mit Bastion-Agent und Acronis-Agent (Cyber Protect).');
  const archives = h('div', { class: 'card' }, h('div', { class: 'tools' }, search, show), list);
  search.oninput = renderList;
  show.onchange = renderList;
  await load();
  el.append(archives, block('Speicherorte', noReader, sources, actions(add, single)));
  ctx.on(['job'], (j) => { if (!j || ['acronis_scan', 'import_image'].includes(j.type)) load().catch(() => {}); });
}
