// Acronis-Import: Speicherorte mit .tibx-Archiven durchsuchen und einzelne
// Backups übernehmen – als Backup eines Rechners oder gleich als neue VM.
import {
  h, api, icon, bytes, num, dt, ago, badge, toast, act, modal, closeModal, confirmBox, field, pageHead, card, onPage, actionMenu,
} from './lib.js';
import { importDialog } from './pages-machines.js';

const view = { q: '', show: 'all' }; // survives the refreshes of the page

const lower = (s) => (s || '').toLowerCase();
const kindText = { full: 'Vollbackup', incremental: 'inkrementell', differential: 'differenziell' };
const plural = (n, one, many) => `${num(n)} ${n === 1 ? one : many}`;

function volumesText(a) {
  if (!a.volumes?.length) return '';
  return a.volumes.map((v) => (v.letter ? v.letter + ': ' : (v.label ? v.label + ' ' : '')) + bytes(v.size)).join(' · ');
}

// The same archive often lies in several sources (a disk and the NAS it is
// copied to): one entry per archive, read from the first source whose agent
// is online.
function collect(sources, imports) {
  const byPath = new Map();
  for (const i of imports) {
    const k = lower(i.archive);
    if (!byPath.has(k)) byPath.set(k, []);
    byPath.get(k).push(i);
  }
  const entries = new Map();
  for (const s of sources) {
    for (const a of s.catalog?.archives || []) {
      const key = lower((a.folder || '') + '\\' + a.name);
      let e = entries.get(key);
      if (!e) {
        e = { key, name: a.name, folder: a.folder, archive: a, places: [], imports: [] };
        entries.set(key, e);
      }
      e.places.push({ source: s, archive: a });
      e.imports.push(...(byPath.get(lower(a.path)) || []));
      if ((a.backups?.length || 0) > (e.archive.backups?.length || 0)) e.archive = a;
    }
  }
  for (const e of entries.values()) {
    e.places.sort((x, y) => Number(y.source.agent_online) - Number(x.source.agent_online));
    e.imports.sort((x, y) => x.job_id - y.job_id);
    e.backups = [...(e.archive.backups || [])].sort((x, y) => y.time - x.time);
    e.done = e.imports.filter((i) => i.status === 'success');
    e.active = e.imports.filter((i) => i.status === 'queued' || i.status === 'running');
    e.failed = e.imports.length && e.imports[e.imports.length - 1].status === 'failed' ? e.imports[e.imports.length - 1] : null;
    const last = e.done[e.done.length - 1] || e.imports.find((i) => i.target_host);
    e.target = last?.target || '';
    e.targetHost = last?.target_host || '';
    e.text = lower([e.name, e.folder, volumesText(e.archive), e.targetHost].join(' '));
  }
  return [...entries.values()].sort((x, y) => x.name.localeCompare(y.name, 'de'));
}

export async function pageAcronis() {
  const [data, agents] = await Promise.all([api('GET', '/api/acronis'), api('GET', '/api/agents')]);
  const seen = new Map();
  onPage('job', (j) => {
    if (j.type !== 'acronis_scan' && j.type !== 'import_image') return;
    if (seen.get(j.id) === j.status) return;
    const first = !seen.has(j.id);
    seen.set(j.id, j.status);
    if (!first || j.status !== 'running') window.dispatchEvent(new Event('bastion-refresh'));
  });
  const readers = agents.filter((a) => a.os === 'windows' && !a.removed && !a.imported && !a.vm);
  const entries = collect(data.sources, data.imports);
  const addBtn = (primary) => h('button', { class: 'btn' + (primary ? ' primary' : ''), onclick: () => sourceDialog(null, readers) }, icon('plus'), 'Speicherort hinzufügen');

  if (!data.sources.length) {
    return h('div', {},
      pageHead('Acronis-Import', 'Backups aus Acronis übernehmen.'),
      card(null,
        h('h2', {}, 'So funktioniert es'),
        howTo(),
        h('div', { class: 'actions' }, addBtn(true),
          h('button', { class: 'btn', onclick: () => importDialog(agents) }, icon('file'), 'Einzelne Datei importieren'))));
  }
  return h('div', {},
    pageHead('Acronis-Import', 'Backup auswählen, „Importieren“ klicken, Rechner oder neue VM wählen – fertig.',
      h('a', { class: 'btn', href: '#/backups?source=Acronis' }, icon('list'), 'Importierte Backups')),
    archiveCard(entries, data.sources, agents),
    sourcesCard(data.sources, readers, agents, addBtn));
}

function howTo() {
  return h('div', { class: 'steps' },
    h('div', {}, h('b', {}, '1'), h('span', {}, h('strong', {}, 'Speicherort hinzufügen'), ' – den Ordner oder die Freigabe, in der Acronis die .tibx-Archive ablegt. Bastion durchsucht ihn mit allen Unterordnern.')),
    h('div', {}, h('b', {}, '2'), h('span', {}, h('strong', {}, 'Rechner auswählen'), ' – jedes gefundene Archiv steht für einen gesicherten Rechner, mit allen Zeitpunkten.')),
    h('div', {}, h('b', {}, '3'), h('span', {}, h('strong', {}, 'Importieren'), ' – als Backup eines vorhandenen oder neuen Rechners, auf Wunsch direkt als neue VM auf Hyper-V oder Proxmox.')));
}

// ---------- gefundene Rechner ----------
function statusOf(e) {
  if (e.active.length) return h('a', { href: '#/jobs/' + e.active[0].job_id }, badge('running', e.active[0].status === 'queued' ? 'wartet' : 'wird importiert'));
  if (e.failed) return h('a', { href: '#/jobs/' + e.failed.job_id, title: e.failed.message || '' }, badge('failed', 'Import fehlgeschlagen'));
  if (e.done.length) return badge('ok', e.done.length === 1 ? 'importiert' : `${e.done.length} importiert`);
  if (e.archive.error && !e.backups.length) return h('span', { title: e.archive.error }, badge('bad', 'nicht lesbar'));
  return badge('', 'neu');
}

function archiveCard(entries, sources, agents) {
  const scanning = sources.some((s) => s.scan_status === 'queued' || s.scan_status === 'running');
  const search = h('input', { type: 'search', 'aria-label': 'Rechner suchen', placeholder: 'Rechner suchen …', value: view.q });
  const chipDefs = [['all', 'Alle'], ['new', 'Noch nicht importiert'], ['done', 'Importiert']];
  const chips = h('div', { class: 'chips' });
  const list = h('div', { class: 'acr-list' });
  const count = h('span', { class: 'muted small' });
  const render = () => {
    chips.replaceChildren(...chipDefs.map(([k, label]) => h('button', { type: 'button', class: 'chip' + (view.show === k ? ' active' : ''), onclick: () => { view.show = k; render(); } }, label)));
    const q = lower(view.q.trim());
    const shown = entries.filter((e) => (!q || e.text.includes(q)) &&
      (view.show === 'all' || (view.show === 'new' ? !e.done.length && !e.active.length : e.done.length || e.active.length)));
    count.textContent = shown.length === entries.length ? plural(entries.length, 'Rechner', 'Rechner') : `${num(shown.length)} von ${num(entries.length)}`;
    list.replaceChildren(...(shown.length ? shown.map((e) => archiveRow(e, agents)) :
      [h('div', { class: 'empty' }, entries.length ? 'Kein Rechner passt zur Suche.' : scanning ? 'Die Speicherorte werden gerade durchsucht …' : 'In den Speicherorten wurden keine Acronis-Archive gefunden.')]));
  };
  search.oninput = () => { view.q = search.value; render(); };
  render();
  return card(h('div', { class: 'row-between' }, h('h2', {}, 'Gefundene Rechner'), count),
    h('div', { class: 'toolbar' }, h('div', { class: 'search grow' }, icon('search'), search), chips),
    list);
}

function archiveRow(e, agents) {
  const newest = e.backups[0];
  const canImport = e.backups.length > 0;
  return h('div', { class: 'acr-row' },
    h('div', { class: 'acr-ic' }, icon('monitor')),
    h('div', { class: 'acr-main' },
      h('div', { class: 'acr-name' }, e.name, ' ', statusOf(e)),
      h('div', { class: 'small muted' }, [volumesText(e.archive), e.archive.size ? bytes(e.archive.size) + ' Archiv' : ''].filter(Boolean).join(' · ') || (e.archive.error ? e.archive.error.slice(0, 140) : '–')),
      e.targetHost ? h('div', { class: 'small' }, 'Gehört zu ', h('a', { href: '#/agents/' + e.target }, e.targetHost)) : null),
    h('div', { class: 'acr-when' },
      newest ? [h('div', {}, dt(newest.time)), h('div', { class: 'small muted' }, e.backups.length > 1 ? `neuestes von ${e.backups.length} Backups` : '1 Backup')] : h('span', { class: 'muted' }, 'keine Backups')),
    h('div', { class: 'acr-act' },
      h('button', { class: 'btn ' + (e.done.length ? '' : 'primary'), disabled: !canImport, onclick: () => importWizard(e, agents) }, icon('download'), 'Importieren')));
}

// ---------- Speicherorte ----------
function sourcesCard(sources, readers, agents, addBtn) {
  return card(h('div', { class: 'row-between' }, h('h2', {}, 'Speicherorte'),
    h('div', { class: 'actions' },
      h('button', { class: 'btn small', onclick: () => importDialog(agents), title: 'Einzelnes .tibx-Archiv oder VHDX-Datei ohne Speicherort' }, icon('file'), 'Einzelne Datei'),
      addBtn(false))),
  h('div', { class: 'acr-list' }, sources.map((s) => sourceRow(s, readers))));
}

function sourceRow(s, readers) {
  const scanning = s.scan_status === 'queued' || s.scan_status === 'running';
  const failed = s.scan_status === 'failed' || s.scan_status === 'canceled';
  const cat = s.catalog;
  let state;
  if (scanning) state = h('span', {}, badge('running', 'wird durchsucht'), ' ', h('a', { class: 'small', href: '#/jobs/' + s.scan_job }, 'Fortschritt'));
  else if (failed) state = h('span', {}, badge('failed', 'Suche fehlgeschlagen'), ' ', h('a', { class: 'small', href: '#/jobs/' + s.scan_job, title: s.scan_message || '' }, 'Protokoll'));
  else if (cat) state = h('span', { class: 'small muted' }, `${plural(cat.archives?.length || 0, 'Archiv', 'Archive')} · durchsucht ${ago(cat.scanned || s.scanned)}`);
  else state = h('span', { class: 'small muted' }, 'noch nicht durchsucht');
  return h('div', { class: 'acr-row' },
    h('div', { class: 'acr-ic' }, icon('folder')),
    h('div', { class: 'acr-main' },
      h('div', { class: 'acr-name' }, s.name),
      h('div', { class: 'small muted mono' }, s.path),
      h('div', { class: 'small muted' }, 'Gelesen von ', h('a', { href: '#/agents/' + s.agent_id }, s.agent_host || s.agent_id), ' ',
        s.agent_online ? badge('ok', 'online') : badge('bad', 'offline')),
      cat?.errors?.length ? h('div', { class: 'small bad-text', title: cat.errors.join('\n') }, `${cat.errors.length} Ordner nicht lesbar`) : null),
    h('div', { class: 'acr-when' }, state),
    h('div', { class: 'acr-act actions' },
      h('button', { class: 'btn small', disabled: scanning, onclick: () => act(() => api('POST', `/api/acronis/${s.id}/scan`), 'Suche gestartet') }, icon('refresh'), 'Durchsuchen'),
      actionMenu(
        h('button', { onclick: () => sourceDialog(s, readers) }, 'Bearbeiten'),
        h('button', { class: 'danger-t', onclick: () => confirmBox('Speicherort entfernen', `„${s.name}“ wird aus Bastion entfernt. Bereits importierte Backups und die Acronis-Archive bleiben unangetastet.`, 'Entfernen', () => api('DELETE', '/api/acronis/' + s.id), true) }, icon('trash'), 'Entfernen'))));
}

// ---------- Import ----------
async function importWizard(e, agents) {
  let targets = [];
  try { targets = (await api('GET', '/api/vm-targets')).filter((t) => t.online && t.target.image_vm); } catch { /* no VM hosts */ }
  const doneIds = new Set(e.done.map((i) => i.backup_id));
  const busyIds = new Set(e.active.map((i) => i.backup_id));
  const firstFree = e.backups.find((b) => !doneIds.has(b.id) && !busyIds.has(b.id)) || e.backups[0];

  // 1. Zeitpunkt
  const when = h('select', {}, e.backups.map((b, i) => h('option', { value: b.id, selected: b === firstFree, disabled: busyIds.has(b.id) },
    `${dt(b.time)} · ${kindText[b.type] || b.type || 'Backup'}${i === 0 ? ' · neuestes' : ''}${doneIds.has(b.id) ? ' · schon importiert' : busyIds.has(b.id) ? ' · wird importiert' : ''}`)));
  const place = h('select', {}, e.places.map((p, i) => h('option', { value: String(i) },
    `${p.source.name} (über ${p.source.agent_host || 'Agent'}${p.source.agent_online ? '' : ', offline'})`)));

  // 2. Rechner
  const machines = agents.filter((a) => !a.removed && !a.vm).sort((x, y) => (x.hostname || '').localeCompare(y.hostname || '', 'de'));
  const target = h('select', {},
    h('option', { value: '' }, `Neuer Rechner „${e.name}“`),
    h('optgroup', { label: 'Vorhandener Rechner' }, machines.map((a) => h('option', { value: a.id, selected: a.id === e.target },
      (a.hostname || a.id) + (a.imported ? ' (nur importierte Backups)' : '') + (a.id === e.target ? ' – bisherige Importe' : '')))));
  const hostname = h('input', { value: e.name });
  const nameField = field('Name des neuen Rechners', hostname, 'Wird ein Bastion-Agent später auf dem Rechner installiert, bietet Bastion an, diese Backups zu übernehmen.');
  const syncTarget = () => { nameField.classList.toggle('hidden', target.value !== ''); };
  target.onchange = syncTarget;
  syncTarget();

  // 3. Danach
  let mode = 'backup';
  const vmBox = h('div', {});
  const choice = (m, ic, title, text, disabled) => h('button', { type: 'button', class: 'choice' + (m === mode ? ' active' : ''), disabled,
    onclick: (ev) => { mode = m; ev.currentTarget.parentNode.querySelectorAll('.choice').forEach((c) => c.classList.toggle('active', c === ev.currentTarget)); vmBox.classList.toggle('hidden', m !== 'vm'); } },
  icon(ic), h('b', {}, title), h('span', { class: 'small muted' }, text));
  const vm = vmFields(e, targets);
  vmBox.append(vm.el);
  vmBox.classList.add('hidden');

  const section = (n, title, ...body) => h('div', { class: 'acr-step' }, h('div', { class: 'acr-step-head' }, h('b', {}, n), h('h3', {}, title)), body);
  const content = h('div', {},
    section('1', 'Welches Backup?', field('Zeitpunkt', when, `${plural(e.backups.length, 'Backup', 'Backups')} im Archiv „${e.name}“.`),
      e.places.length > 1 ? field('Lesen aus', place, 'Das Archiv liegt in mehreren Speicherorten.') : null),
    section('2', 'Zu welchem Rechner gehört es?', field('Rechner', target, 'Läuft auf dem Rechner schon ein Bastion-Agent, ihn auswählen – dann stehen die Backups beieinander.'), nameField),
    section('3', 'Was soll passieren?',
      h('div', { class: 'choices' },
        choice('backup', 'download', 'Nur importieren', 'Das Backup steht danach unter „Backups“ und kann jederzeit wiederhergestellt werden.'),
        choice('vm', 'vm', 'Importieren und als VM starten', targets.length ? 'Legt danach eine neue VM auf Hyper-V oder Proxmox an.' : 'Kein Hyper-V- oder Proxmox-Host online.', !targets.length)),
      vmBox));

  modal(`Importieren: ${e.name}`, content, [
    h('button', { class: 'btn primary', onclick: async (ev) => {
      // read from the chosen source, or from one that lists the chosen backup
      const has = (x) => x.archive.backups?.some((b) => b.id === when.value);
      const picked = e.places[Number(place.value) || 0];
      const p = has(picked) ? picked : e.places.find(has) || picked;
      const body = { source_id: p.source.id, archive: p.archive.path, backup_id: when.value, source: 'Acronis', target: target.value };
      if (!target.value) { body.new_entry = true; body.hostname = hostname.value.trim(); }
      if (mode === 'vm') {
        const v = vm.value();
        if (!v) return;
        body.then_vm = v;
      }
      ev.currentTarget.disabled = true;
      try {
        const r = await api('POST', '/api/import', body);
        closeModal();
        toast(mode === 'vm' ? 'Import gestartet – die VM wird danach angelegt' : 'Import gestartet');
        location.hash = '#/jobs/' + r.job_id;
      } catch (err) { ev.currentTarget.disabled = false; toast(err.message, true); }
    } }, icon('download'), 'Importieren'),
  ], true);
}

// vmFields: the few settings a new VM from an image needs.
function vmFields(e, targets) {
  const host = h('select', {}, targets.map((t) => h('option', { value: t.agent_id }, `${t.hostname} (${t.target.kind === 'proxmox' ? 'Proxmox' : t.target.cluster ? 'Hyper-V-Cluster ' + t.target.cluster : 'Hyper-V'})`)));
  const name = h('input', { value: e.name });
  const cpus = h('input', { type: 'number', min: 1, max: 64, value: 2 });
  const mem = h('input', { type: 'number', min: 2, max: 1024, value: 8 });
  const storage = h('select', {});
  const recovery = h('select', {});
  const network = h('select', {});
  const start = h('input', { type: 'checkbox', checked: true });
  const storageField = field('Speicher für die Platten', storage);
  const el = h('div', { class: 'acr-vm' },
    h('div', { class: 'form-grid' }, field('Zielhost', host), field('Name der VM', name)),
    h('div', { class: 'form-grid' }, field('CPUs', cpus), field('Arbeitsspeicher (GB)', mem)),
    storageField,
    h('div', { class: 'form-grid' },
      field('Netz für die Wiederherstellung', recovery, 'Mit DHCP und Zugang zum Bastion-Server; wird vor dem ersten Start entfernt.'),
      field('Netz danach', network, 'Leer lassen, solange das Original noch läuft.')),
    h('label', { class: 'check' }, start, 'VM nach der Wiederherstellung starten'));
  const opt = (v, text) => h('option', { value: v }, text ?? v);
  const sync = () => {
    const t = targets.find((x) => x.agent_id === host.value)?.target;
    if (!t) return;
    const nets = t.kind === 'proxmox' ? t.bridges || [] : t.switches || [];
    storageField.classList.toggle('hidden', t.kind !== 'proxmox');
    storage.replaceChildren(...(t.storages || []).map((st) => opt(st.name, `${st.name} (${bytes(st.free)} frei)`)));
    recovery.replaceChildren(opt('', 'Bitte wählen …'), ...nets.map((n) => opt(n)));
    if (nets.length === 1) recovery.value = nets[0];
    network.replaceChildren(opt('', 'nicht verbunden'), ...nets.map((n) => opt(n)));
  };
  host.onchange = sync;
  sync();
  const value = () => {
    const t = targets.find((x) => x.agent_id === host.value)?.target;
    if (!t) { toast('Zielhost auswählen', true); return null; }
    if (!recovery.value) { toast('Netz für die Wiederherstellung auswählen', true); recovery.focus(); return null; }
    if (!name.value.trim()) { toast('Namen der VM angeben', true); return null; }
    const v = { agent_id: host.value, name: name.value.trim(), cpus: Number(cpus.value) || 2, memory_mib: Math.round((Number(mem.value) || 8) * 1024),
      recovery_switch: recovery.value, network: network.value, start: start.checked };
    if (t.kind === 'proxmox') v.storage = storage.value;
    return v;
  };
  return { el, value };
}

function sourceDialog(s, readers) {
  if (!readers.length) { toast('Es wird ein Windows-Rechner mit Acronis-Agent und Bastion-Agent gebraucht.', true); return; }
  const name = h('input', { value: s?.name || '', placeholder: 'z. B. Acronis-NAS' });
  const path = h('input', { value: s?.path || '', class: 'mono', placeholder: '\\\\nas\\acronis' });
  const reader = h('select', {}, readers.map((a) => h('option', { value: a.id, selected: a.id === s?.agent_id }, a.hostname + (a.online ? '' : ' (offline)'))));
  const user = h('input', { value: s?.username || '', placeholder: 'leer = Rechte des Agents', autocomplete: 'off' });
  const pass = h('input', { type: 'password', autocomplete: 'new-password', placeholder: s?.has_password ? 'unverändert' : '' });
  const arcPass = h('input', { type: 'password', autocomplete: 'new-password', placeholder: s?.has_archive_password ? 'unverändert' : 'nur bei verschlüsselten Archiven' });
  modal(s ? 'Speicherort bearbeiten' : 'Speicherort hinzufügen', h('div', {},
    field('Ordner oder Freigabe', path, 'Hier legt Acronis die .tibx-Archive ab. Alle Unterordner werden durchsucht.'),
    field('Name', name, 'Frei wählbar, z. B. „NAS Standort Nord“.'),
    field('Gelesen von', reader, 'Ein Windows-Rechner mit Acronis-Agent (Cyber Protect) und Bastion-Agent, der den Ordner erreicht.'),
    h('details', { class: 'fold', open: !!(s?.username || s?.has_archive_password) }, h('summary', {}, 'Zugangsdaten (falls nötig)'),
      h('div', { class: 'form-grid' }, field('Benutzer der Freigabe', user), field('Passwort', pass)),
      field('Archiv-Passwort', arcPass, 'Für verschlüsselte Archive; gilt für alle Archive dieses Speicherorts.'),
      h('p', { class: 'small muted' }, 'Passwörter werden verschlüsselt gespeichert und nur mit dem jeweiligen Auftrag an den lesenden Agent übergeben.')),
  ),
  h('button', { class: 'btn primary', onclick: async () => {
    const body = { name: name.value, path: path.value, agent_id: reader.value, username: user.value, password: pass.value, archive_password: arcPass.value };
    try {
      if (s) await api('PUT', '/api/acronis/' + s.id, body); else await api('POST', '/api/acronis', body);
      closeModal();
      toast(s ? 'Gespeichert' : 'Speicherort angelegt – wird jetzt durchsucht');
      window.dispatchEvent(new Event('bastion-refresh'));
    } catch (e) { toast(e.message, true); }
  } }, s ? 'Speichern' : 'Hinzufügen und durchsuchen'), true);
}
