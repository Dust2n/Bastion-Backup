// Backup-Pläne, Speicherorte und Aufträge.
import {
  h, api, icon, bytes, num, dt, dur, badge, jobText, osText, can, toast, act, progress, meter, barChart, table, modal, closeModal,
  confirmBox, formData, field, pageHead, card, fold, onPage,
} from './lib.js';
import { jobTable, jobStatus, machineType, typeBadge, volumePicker, normVolume, vmPlans } from './pages-machines.js';
import { restoreCard } from './restores.js';
import { frequencies, weekdays, readSchedule, writeSchedule, describeSchedule } from './plan-schedule.js';

// ---------- Pläne ----------
const scheduleText = cron => describeSchedule(cron) || h('code', {}, cron);
function schedulePicker(cron) {
  const initial = readSchedule(cron);
  const frequency = h('select', {}, Object.entries(frequencies).map(([value, name]) =>
    h('option', { value, selected: value === initial.type }, name)));
  const time = h('input', { type: 'time', value: initial.time, required: true });
  const day = h('select', {}, weekdays.map((name, value) =>
    h('option', { value, selected: value === Number(initial.day) }, name)));
  const custom = h('input', { class: 'mono', value: cron, required: true });
  const controls = [[day, 'Wochentag', ['weekly']], [time, 'Startzeit am Server', ['daily', 'weekdays', 'weekly', 'monthly']],
    [custom, 'Cron-Ausdruck (Minute Stunde Tag Monat Wochentag)', ['custom']]];
  const fields = controls.map(([el, label]) => field(label, el));
  const sync = () => controls.forEach(([el, , types], i) => { fields[i].hidden = el.disabled = !types.includes(frequency.value); });
  frequency.onchange = sync;
  sync();
  return { fields: [field('Zeitplan', frequency), ...fields],
    value: () => writeSchedule(frequency.value, time.value, day.value, custom.value) };
}
const planButton = (text, onclick, disabled = false) => h('button', { type: 'button', class: 'btn small', onclick, disabled }, text);
const filterSelect = (title, items, onchange) => h('select', { 'aria-label': title, onchange },
  [['', title], ...items].map(([value, name]) => h('option', { value }, name)));
function pager(page, size, total, go) {
  if (total <= size) return null;
  return h('div', { class: 'plan-pager' },
    planButton('Zurück', () => go(page - 1), !page),
    h('span', { class: 'muted small' }, `Seite ${page + 1} von ${Math.ceil(total / size)}`),
    planButton('Weiter', () => go(page + 1), (page + 1) * size >= total));
}

function planScope(entry, agents, store) {
  const { plan: p } = entry;
  const targets = new Set(p.targets || []);
  const members = [];
  for (const a of agents) {
    if (p.kind !== 'vm' && (targets.has('all') || targets.has('agent:' + a.id) || (a.group && targets.has('group:' + a.group)))) {
      members.push([a.hostname, 'Agent', a.ips?.join(', ') || osText(a.os), a.id]);
    }
    for (const v of a.vms || []) {
      if (vmPlans(v, a, [entry]).length) members.push([v.name, 'VM', a.hostname, v.id]);
    }
  }
  const retention = [['keep_last', 'letzte'], ['keep_daily', 'tägliche'], ['keep_weekly', 'wöchentliche'], ['keep_monthly', 'monatliche']]
    .filter(([k]) => p[k]).map(([k, label]) => p[k] + ' ' + label).join(' · ');
  const list = h('div', { class: 'scope-members' });
  const filter = h('input', { type: 'search', 'aria-label': 'Im Plan suchen', placeholder: 'Im Plan suchen', oninput: () => render() });
  function render(page = 0) {
    const q = filter.value.trim().toLowerCase();
    const rows = members.filter(row => row.join(' ').toLowerCase().includes(q));
    const view = rows.slice(page * 8, page * 8 + 8).map(([name, type, host, id]) => h('details', {},
      h('summary', {}, h('b', {}, name), h('span', { class: 'muted' }, type + ' · ' + host)),
      h('div', {}, type === 'VM' ? 'VM-ID' : 'Agent-ID', ' · ', h('code', {}, id)),
      h('div', {}, 'Nächster Lauf · ', entry.next || (p.enabled ? 'Manuell' : 'Pausiert')),
      h('div', {}, 'Speicherort · ', store?.name || 'Unbekannt')));
    const nav = pager(page, 8, rows.length, render);
    list.replaceChildren(...view, ...(!rows.length ? [h('p', { class: 'muted' }, 'Keine passende Maschine')] : []), ...(nav ? [nav] : []));
  }
  render();
  return h('section', { class: 'card plan-scope' },
    h('div', { class: 'row-between' }, h('h2', {}, p.name),
      h('div', { class: 'actions' }, h('a', { class: 'btn', href: '#/plans/' + p.id }, can('admin') ? 'Plan bearbeiten' : 'Plandetails'),
        h('a', { href: '#/plans', class: 'icon-btn', 'aria-label': 'Plan schließen' }, icon('x')))),
    h('div', { class: 'grid two' },
      h('dl', { class: 'kv' },
        h('dt', {}, 'Zeitplan'), h('dd', {}, scheduleText(p.schedule)),
        h('dt', {}, 'Nächster Lauf'), h('dd', {}, entry.next || (p.enabled ? 'Manuell' : 'Pausiert')),
        h('dt', {}, 'Speicherort'), h('dd', {}, store ? h('a', { href: '#/storages?store=' + store.id }, store.name) : 'Unbekannt'),
        h('dt', {}, 'Aufbewahrung'), h('dd', {}, retention || 'Keine automatische Löschung')),
      h('div', {}, h('div', { class: 'row-between' }, h('b', {}, 'Maschinen im Plan · ' + num(members.length)), members.length > 8 ? filter : null), list)));
}

export async function pagePlans(query = '') {
  const [plans, storages, agents] = await Promise.all([api('GET', '/api/plans'), api('GET', '/api/storages'), api('GET', '/api/plan-machines')]);
  const index = new Map(agents.map((a) => [a.id, a]));
  // Resolve selected machines once so typing never issues another request.
  const searchable = (p) => {
    const words = new Set([p.name, storeName(p.storage_id)]);
    const add = (a) => {
      if (!a) return;
      if (p.kind === 'vm') {
        for (const v of a.vms || []) {
          if (!p.paths?.length || p.paths.some((name) => name.toLowerCase() === v.name.toLowerCase())) words.add(v.name);
        }
      }
      words.add(a.hostname);
      if (a.group) words.add(a.group);
      for (const ip of a.ips || []) words.add(ip);
    };
    for (const t of p.targets || []) {
      if (t === 'all') agents.forEach(add);
      else if (t.startsWith('agent:')) add(index.get(t.slice(6)));
      else if (t.startsWith('group:')) agents.filter((a) => a.group === t.slice(6)).forEach(add);
      else if (t.startsWith('vm:')) {
        const [, id, ...parts] = t.split(':');
        const vm = parts.join(':');
        const host = index.get(id);
        if (!host) continue;
        words.add(host.hostname);
        for (const v of host.vms || []) if (vm === '*' || vm === v.id) words.add(v.name);
      }
    }
    return [...words].join('\n').toLowerCase();
  };
  const store = id => storages.find(s => id ? s.id === id : s.is_default);
  const storeName = id => store(id)?.name || 'Unbekannt';
  const selectedID = Number(new URLSearchParams(query).get('selected'));
  const selected = plans.find(x => x.plan.id === selectedID);
  const searchText = new Map(plans.map(({ plan }) => [plan.id, searchable(plan)]));
  const list = h('div', { class: 'plan-list' });
  const result = h('span', { role: 'status', class: 'muted small' });
  const search = h('input', { type: 'search', placeholder: 'Plan, Maschine oder Speicherort suchen', 'aria-label': 'Plan, Maschine oder Speicherort suchen', oninput: () => render() });
  const kind = filterSelect('Alle Arten', [['image', 'Image'], ['files', 'Dateien und Ordner']], () => render());
  const status = filterSelect('Alle Status', [['on', 'Aktiv'], ['off', 'Pausiert'], ['empty', 'Ohne Maschinen']], () => render());
  const run = (x) => confirmBox('Plan jetzt starten?', `„${x.plan.name}“ umfasst ${x.agents} ${x.agents === 1 ? 'Maschine' : 'Maschinen'}. Bereits laufende Aufträge werden übersprungen.`, 'Jetzt sichern', async () => {
    const r = await api('POST', '/api/plans/' + x.plan.id + '/run');
    toast(r.queued === 1 ? 'Ein Auftrag eingeplant' : r.queued + ' Aufträge eingeplant');
  });
  function render(page = 0) {
    const q = search.value.trim().toLowerCase();
    const filtered = plans.filter(({ plan: p, agents }) =>
      (!kind.value || kind.value === (p.kind === 'files' ? 'files' : 'image')) &&
      (!status.value || (status.value === 'empty' ? !agents : p.enabled === (status.value === 'on'))) &&
      (!q || searchText.get(p.id).includes(q)));
    result.textContent = filtered.length + ' von ' + plans.length;
    const rows = table([
      ['Backup-Plan', ({ plan: p }) => h('div', {}, h('a', { class: 'plan-name', href: '#/plans?selected=' + p.id }, p.name),
        h('div', { class: 'muted small' }, p.kind === 'files' ? 'Dateien und Ordner' : 'Image'))],
      ['Status', ({ plan: p }) => p.enabled ? badge('success', 'Aktiv') : badge('', 'Pausiert')],
      ['Maschinen', (x) => x.agents ? h('div', {}, h('b', {}, x.agents), x.guests ? h('div', { class: 'small muted' }, 'davon ' + x.guests + (x.guests === 1 ? ' VM' : ' VMs')) : null) : badge('warn', 'Keine')],
      ['Zeitplan', (x) => h('div', {}, scheduleText(x.plan.schedule), x.next ? h('div', { class: 'muted small' }, 'Nächster Lauf ' + x.next) : null)],
      ['Speicherort', ({ plan: p }) => store(p.storage_id) ? h('a', { href: '#/storages?store=' + store(p.storage_id).id }, storeName(p.storage_id)) : 'Unbekannt'],
      ['', (x) => h('div', { class: 'actions' }, h('a', { class: 'btn small', href: '#/plans/' + x.plan.id }, can('admin') ? 'Bearbeiten' : 'Details'),
        can('operator') ? h('button', { class: 'btn small', disabled: !x.agents, onclick: () => run(x) }, icon('play'), 'Jetzt sichern') : null)],
    ], filtered.slice(page * 20, page * 20 + 20), { empty: 'Keine passenden Pläne', stack: true });
    list.replaceChildren(rows, ...[pager(page, 20, filtered.length, render)].filter(Boolean));
  }
  render();
  const active = plans.filter((x) => x.plan.enabled).length;
  return h('div', {},
    pageHead('Backup-Pläne', plans.length ? active + ' aktiv · ' + (plans.length - active) + ' pausiert' : null,
      can('admin') ? h('a', { href: '#/plans/new', class: 'btn primary' }, icon('plus'), 'Neuer Plan') : null),
    selectedID && !selected ? h('p', { class: 'callout warn' }, 'Der gewählte Plan ist nicht mehr verfügbar.') : null,
    selected && planScope(selected, agents, store(selected.plan.storage_id)),
    plans.length ? card(null, h('div', { class: 'plan-filters' }, search, kind, status, result), list)
      : card(null, h('div', { class: 'empty' }, 'Noch keine Backup-Pläne. ', can('admin') ? h('a', { href: '#/plans/new' }, 'Ersten Plan anlegen') : null)));
}

// Only translate old host/name plans if the complete selection is unambiguous.
// Preserve the old representation on save until the user actually changes targets.
function initialTargets(p, agents) {
  if (p.kind !== 'vm') return p.targets || [];
  const out = [];
  for (const t of p.targets || []) {
    const host = agents.find((a) => 'agent:' + a.id === t);
    if (!host) return null;
    const prefix = 'vm:' + host.id + ':';
    if (!p.paths?.length) out.push(prefix + '*');
    for (const name of p.paths || []) {
      const match = (host.vms || []).filter((v) => v.name.toLowerCase() === name.toLowerCase());
      if (match.length !== 1) return null;
      out.push(prefix + match[0].id);
    }
  }
  return out.length ? out : null;
}

function machinePicker(agents, targets, legacy, onChange) {
  const rows = [];
  const groups = [...new Set(agents.map((a) => a.group).filter(Boolean))].sort();
  const rules = [['all', 'Alle Maschinen mit Agent'], ...groups.map((g) => ['group:' + g, 'Gruppe ' + g])];
  for (const host of agents) {
    const add = (a, key, label, detail, inherited) => rows.push({ a, key, label, detail, inherited, group: host.group,
      text: [label, host.hostname, host.group, ...(host.ips || [])].join(' ').toLowerCase() });
    add(host, 'agent:' + host.id, host.hostname, host.ips?.[0] || osText(host.os), ['all', 'group:' + host.group]);
    if (legacy || !host.vms?.length) continue;
    const prefix = 'vm:' + host.id + ':';
    rules.push([prefix + '*', 'Alle VMs auf ' + host.hostname]);
    for (const v of host.vms) add({ vm: true }, prefix + v.id, v.name, 'Host ' + host.hostname, [prefix + '*']);
  }
  rows.sort((a, b) => a.label.localeCompare(b.label, 'de', { numeric: true }));
  const ruleLabels = new Map(rules);
  const known = new Set([...ruleLabels.keys(), ...rows.map((r) => r.key)]);
  const inherited = (r) => r.inherited.find((t) => targets.has(t));
  const selected = (r) => targets.has(r.key) || !!inherited(r);
  const list = h('div', { class: 'target-list' });
  const total = h('strong', { role: 'status' });
  const controls = h('div', { class: 'row-between target-controls' });
  const tags = h('div', { class: 'actions target-tags' });
  const foot = h('div');
  let kind = 'image', page = 0;
  const reset = () => { page = 0; render(); };
  const search = h('input', { type: 'search', placeholder: 'Name, IP oder Host suchen', 'aria-label': 'Maschinen suchen', oninput: reset });
  const type = filterSelect('Alle Typen', [['pc', 'PC'], ['server', 'Server'], ['vm', 'VM']], reset);
  const group = filterSelect('Alle Gruppen', groups.map((g) => [g, g]), reset);
  const only = h('input', { type: 'checkbox', onchange: reset });
  const rule = filterSelect('Automatische Auswahl hinzufügen', rules, () => {
    if (rule.value) targets.add(rule.value);
    rule.value = '';
    reset();
  });
  const compatible = (r) => !r.a.vm || kind === 'image';
  function render() {
    const q = search.value.trim().toLowerCase();
    const allowed = rows.filter(compatible);
    const matches = allowed.filter((r) => (!q || r.text.includes(q)) && (!type.value || machineType(r.a) === type.value)
      && (!group.value || group.value === r.group) && (!only.checked || selected(r)));
    const n = allowed.filter(selected).length;
    total.textContent = n + ' von ' + allowed.length + ' ausgewählt';
    const size = 10;
    page = Math.max(0, Math.min(page, Math.ceil(matches.length / size) - 1));
    const visible = matches.slice(page * size, (page + 1) * size);
    const extra = [...targets].filter((t) => ruleLabels.has(t) || !known.has(t));
    tags.replaceChildren(...extra.map((t) => planButton((ruleLabels.get(t) || 'Nicht verfügbar · ' + t) + ' ×', () => { targets.delete(t); reset(); })));
    const choose = matches.filter((r) => !selected(r));
    const remove = matches.filter((r) => targets.has(r.key) && !inherited(r));
    controls.replaceChildren(total, h('div', { class: 'actions' },
      planButton('Alle Treffer wählen (' + matches.length + ')', () => { choose.forEach((r) => targets.add(r.key)); render(); }, !choose.length),
      planButton('Treffer abwählen', () => { remove.forEach((r) => targets.delete(r.key)); render(); }, !remove.length)));
    list.replaceChildren(...visible.map((r) => {
      const from = inherited(r);
      const box = h('input', { type: 'checkbox', 'aria-label': r.label + ' · ' + r.detail, checked: selected(r), disabled: !!from, onchange: () => {
        if (box.checked) targets.add(r.key); else targets.delete(r.key);
        const index = visible.indexOf(r);
        render();
        const inputs = list.querySelectorAll('input');
        inputs[Math.min(index, inputs.length - 1)]?.focus({ preventScroll: true });
      } });
      return h('label', { class: 'target-row' + (selected(r) ? ' selected' : '') }, box,
        h('span', {}, h('b', {}, r.label), h('span', { class: 'muted small' }, r.detail)),
        typeBadge(r.a), h('span', { class: 'small muted' }, from ? ruleLabels.get(from) : r.group || '–'));
    }));
    if (!visible.length) list.append(h('div', { class: 'empty' }, allowed.length ? 'Keine passenden Maschinen' : 'Keine Maschinen verfügbar'));
    const nav = pager(page, size, matches.length, (next) => { page = next; render(); list.scrollIntoView({ block: 'nearest' }); });
    foot.replaceChildren(...(nav ? [nav] : []));
    onChange?.();
  }
  const hint = h('p', { class: 'muted small' });
  const setKind = (value) => {
    kind = value;
    for (const option of rule.options) option.hidden = kind === 'files' && option.value.startsWith('vm:');
    hint.textContent = legacy ? 'Dieser ältere Plan wählt VMs über ihre Hosts und Namen aus.' : kind === 'image'
      ? 'VMs werden über ihren Host oder Proxy gesichert. Den Host nur wählen, wenn er selbst gesichert werden soll.'
      : 'Für einzelne Dateien und Ordner braucht die Maschine einen eigenen Agent.';
    reset();
  };
  return { setKind, element: card('2. Maschinen auswählen', hint,
    h('div', { class: 'plan-filters' }, search, type, group, h('label', { class: 'check' }, only, 'Nur Auswahl')),
    controls, tags, list, foot,
    fold('Gruppen und neue Maschinen automatisch einschließen',
      h('p', { class: 'muted small' }, 'Gruppen enthalten nur Agents. VMs separat auswählen.'),
      rule)) };
}

export async function pagePlanEdit(id, query = '') {
  const [agents, plans, storages] = await Promise.all([api('GET', '/api/plan-machines'), id === 'new' ? [] : api('GET', '/api/plans'), api('GET', '/api/storages')]);
  const p = id === 'new'
    ? { name: '', kind: 'image', schedule: '0 22 * * *', paths: [], excludes: [], keep_last: 0, keep_daily: 14, keep_weekly: 8, keep_monthly: 12, bandwidth_kbps: 0, use_snapshot: true, enabled: true, targets: [], storage_id: 0 }
    : plans.find((x) => x.plan.id === Number(id))?.plan;
  if (!p) throw new Error('Plan nicht gefunden');
  if (id === 'new') {
    const context = new URLSearchParams(query);
    if (context.has('host') || context.has('vm')) {
      const host = agents.find(a => a.id === context.get('host'));
      const vm = host?.vms?.find(v => v.id === context.get('vm'));
      if (!vm) throw Error('Die gewählte VM ist nicht mehr verfügbar. Bitte den Host prüfen.');
      p.targets = ['vm:' + host.id + ':' + vm.id];
      p.name = vm.name;
    }
    if (context.has('store')) {
      const store = storages.find(s => s.id === Number(context.get('store')));
      if (!store?.online) throw Error('Der gewählte Speicherort ist nicht erreichbar.');
      p.storage_id = store.id;
    }
  }
  const def = storages.find((s) => s.is_default);
  const curStorage = p.storage_id || def?.id;
  const initial = initialTargets(p, agents);
  const legacy = initial === null;
  const targets = new Set(initial || p.targets);
  // Drive-letter excludes ("F:") from older plans become volume choices.
  const driveRe = /^[a-z]:[\\/]?\*?$/i;
  const skip = new Set([...(p.skip_volumes || []), ...(p.excludes || []).filter((x) => driveRe.test(x.trim()))].map(normVolume));
  const excludes = (p.excludes || []).filter((x) => !driveRe.test(x.trim()));
  const covered = () => agents.filter((a) => targets.has('all') || targets.has('agent:' + a.id) || (a.group && targets.has('group:' + a.group)));
  let vols = null;
  const picker = machinePicker(agents, targets, legacy, () => {
    if (!vols) return;
    volCard.hidden = !covered().length;
    vols.render();
  });
  vols = volumePicker(skip, covered);
  const volCard = card('Laufwerke',
    h('p', { class: 'muted small' }, 'Nur gewählte Laufwerke werden gesichert. System- und Startpartitionen sind immer enthalten.'),
    vols.element);
  const schedule = schedulePicker(p.schedule);
  const pathsArea = h('textarea', { name: 'paths', placeholder: 'C:\\Users\nD:\\Daten\n/home' }, (legacy || p.kind === 'files' ? p.paths || [] : []).join('\n'));
  const pathsWrap = field(legacy ? 'VM-Namen auf den gewählten Hosts (eine pro Zeile, leer für alle)' : 'Zu sichernde Ordner (einer pro Zeile)', pathsArea);
  const kindInput = h('select', { name: 'kind', disabled: legacy, onchange: () => {
    if (kindInput.value === 'files' && [...targets].some((t) => t.startsWith('vm:'))) {
      kindInput.value = 'image';
      toast('Wähle zuerst die VMs ohne eigenen Agent ab. Für sie ist ein Image erforderlich.', true);
      return;
    }
    setKind();
  } }, h('option', { value: 'image', selected: p.kind !== 'files' }, 'Image'),
       h('option', { value: 'files', selected: p.kind === 'files' }, 'Dateien und Ordner'));
  const setKind = () => {
    pathsWrap.classList.toggle('hidden', !legacy && kindInput.value === 'image');
    volCard.classList.toggle('hidden', legacy || kindInput.value !== 'image');
    picker.setKind(kindInput.value);
  };
  setKind();
  const storeSel = h('select', { name: 'storage_id' }, storages.map((s) => h('option', { value: s.id, selected: s.id === curStorage, disabled: !s.online },
    `${s.name} – ${s.path}${s.online ? ` (${bytes(s.free)} frei)` : ' (nicht erreichbar)'}`)));

  const form = h('form', { onsubmit: (e) => e.preventDefault() },
    card('1. Was soll gesichert werden?',
      h('div', { class: 'form-grid' },
        field('Name', h('input', { name: 'name', value: p.name, required: true, placeholder: 'z. B. Arbeitsplätze täglich' })),
        field('Art', kindInput)),
      pathsWrap,
      h('label', { class: 'check' }, h('input', { type: 'checkbox', name: 'enabled', checked: p.enabled }), 'Plan aktiv')),
    picker.element,
    volCard,
    card('3. Zeitplan und Speicherort',
      h('div', { class: 'form-grid' },
        schedule.fields,
        field('Speicherort', storeSel, h('span', {}, 'Wo die Backups liegen. ', h('a', { href: '#/storages' }, 'Speicherorte verwalten'))))),
    card('4. Aufbewahrung',
      h('div', { class: 'form-grid four' },
        field('Letzte Backups', h('input', { type: 'number', min: 0, name: 'keep_last', value: p.keep_last })),
        field('Tägliche', h('input', { type: 'number', min: 0, name: 'keep_daily', value: p.keep_daily })),
        field('Wöchentliche', h('input', { type: 'number', min: 0, name: 'keep_weekly', value: p.keep_weekly })),
        field('Monatliche', h('input', { type: 'number', min: 0, name: 'keep_monthly', value: p.keep_monthly }))),
      h('small', { class: 'muted' }, 'Alle Werte 0 = nichts wird automatisch gelöscht.')),
    fold('Erweiterte Optionen für Bandbreite, Snapshots und Ausschlüsse',
      h('div', { class: 'form-grid' }, field('Bandbreite pro Maschine (KB/s, 0 = unbegrenzt)', h('input', { type: 'number', min: 0, name: 'bandwidth_kbps', value: p.bandwidth_kbps }))),
      h('label', { class: 'check' }, h('input', { type: 'checkbox', name: 'use_snapshot', checked: p.use_snapshot }), 'Snapshot verwenden (VSS / LVM / btrfs) – Sicherung im laufenden Betrieb'),
      field('Ausschlüsse (einer pro Zeile, relativ, * erlaubt)', h('textarea', { name: 'excludes', placeholder: 'Users/*/AppData/Local/Microsoft/Windows/INetCache/*\n*.tmp' }, excludes.join('\n')),
        'Gilt innerhalb jedes Laufwerks. Ganze Laufwerke wählst du oben unter „Laufwerke“ ab. Auslagerungs-, Ruhezustands- und Temp-Dateien werden bei Image-Backups automatisch ausgelassen.')),
    h('div', { class: 'actions sticky-actions' },
      can('admin') ? h('button', { type: 'button', class: 'btn primary', onclick: save }, icon('check'), 'Speichern') : null,
      h('a', { href: '#/plans', class: 'btn' }, 'Zurück'),
      can('admin') && id !== 'new' ? h('button', { type: 'button', class: 'btn danger-o', onclick: () => confirmBox('Plan löschen', 'Der Plan wird gelöscht. Vorhandene Backups bleiben erhalten.', 'Löschen', async () => { await api('DELETE', '/api/plans/' + id); location.hash = '#/plans'; }, true) }, icon('trash'), 'Löschen') : null));

  async function doSave(move) {
    const f = formData(form);
    const unchangedVM = p.kind === 'vm' && !legacy && f.kind === 'image' && targets.size === initial.length && initial.every((t) => targets.has(t));
    const body = { ...f, kind: unchangedVM || legacy ? 'vm' : f.kind,
      storage_id: Number(f.storage_id) === def?.id && !p.storage_id ? 0 : Number(f.storage_id),
      schedule: schedule.value(), paths: unchangedVM ? p.paths : legacy || f.kind === 'files' ? f.paths.split('\n') : [],
      excludes: f.excludes.split('\n'), skip_volumes: f.kind === 'image' ? [...skip] : [], targets: unchangedVM ? p.targets : [...targets] };
    try {
      const r = await api(id === 'new' ? 'POST' : 'PUT', id === 'new' ? '/api/plans' : `/api/plans/${id}${move ? '?move=1' : ''}`, body);
      if (r.move_error) toast('Verschieben nicht gestartet: ' + r.move_error, true);
      else if (r.move_job) { toast('Plan gespeichert, Backups werden verschoben'); location.hash = '#/jobs/' + r.move_job; return; }
      else toast('Plan gespeichert');
      location.hash = '#/plans?selected=' + r.id;
    } catch (e) { toast(e.message, true); }
  }
  function save() {
    if (!form.reportValidity()) return;
    if (!targets.size) return toast('Mindestens eine Maschine oder Auswahlregel festlegen.', true);
    if (!storeSel.value || (storeSel.selectedOptions[0]?.disabled && (id === 'new' || Number(storeSel.value) !== curStorage))) return toast('Erreichbaren Speicherort auswählen.', true);
    const changed = id !== 'new' && Number(storeSel.value) !== curStorage;
    if (!changed) return doSave(false);
    const to = storages.find((s) => s.id === Number(storeSel.value));
    modal('Speicherort ändern', h('div', {},
      h('p', {}, `Neue Backups dieses Plans werden ab jetzt in „${to?.name}“ gespeichert.`),
      h('p', {}, 'Sollen die vorhandenen Backups dorthin verschoben werden? Die Daten werden kopiert, im Ziel geprüft und erst dann umgestellt. Der alte Speicherplatz wird bei der nächsten Bereinigung frei.')),
    [h('button', { class: 'btn', onclick: () => { closeModal(); doSave(false); } }, 'Nur neue Backups'),
      h('button', { class: 'btn primary', onclick: () => { closeModal(); doSave(true); } }, icon('upload'), 'Vorhandene verschieben')]);
  }
  return h('div', { class: 'plan-editor' }, pageHead(id === 'new' ? 'Neuer Backup-Plan' : p.name, id === 'new' ? null : can('admin') ? 'Plan bearbeiten' : 'Plandetails'), form);
}

// ---------- Speicherorte ----------
export async function pageStorages(query = '') {
  const [list, plans] = await Promise.all([api('GET', '/api/storages'), api('GET', '/api/plans')]);
  const selected = Number(new URLSearchParams(query).get('store'));
  const assigned = s => plans.filter(({ plan }) => plan.storage_id ? plan.storage_id === s.id : s.is_default);
  list.sort((a, b) => Number(b.id === selected) - Number(a.id === selected));
  return h('div', {},
    pageHead('Speicherorte', null,
      can('admin') ? h('button', { class: 'btn primary', onclick: storageDialog }, icon('plus'), 'Speicherort hinzufügen') : null),
    !list.length ? card('Noch keine Speicherorte', 'Füge ein Laufwerk oder eine Netzwerkfreigabe hinzu.') : null,
    h('div', { class: 'grid cards' }, list.map((s) => h('section', { class: 'card store-card' + (s.online ? '' : ' offline') + (s.id === selected ? ' selected-store' : '') },
      h('div', { class: 'row-between' }, h('div', { class: 'cell-main' }, h('div', { class: 'kpi-ic' }, icon(s.kind === 'smb' ? 'link' : 'hdd')), h('div', {}, h('h3', {}, s.name), h('div', { class: 'small muted mono' }, s.path))),
        h('div', { class: 'actions' }, s.is_default ? badge('info', 'Standard') : null, s.online ? badge('ok', 'Online') : badge('bad', 'Offline'))),
      s.online ? h('div', {},
        s.total ? meter(s.total - s.free, s.total, `${bytes(s.free)} von ${bytes(s.total)} frei`) : h('p', { class: 'muted' }, 'Kapazität unbekannt'),
        h('dl', { class: 'kv small' },
          h('dt', {}, 'Belegt durch Bastion'), h('dd', {}, bytes(s.used), s.logical ? h('span', { class: 'muted' }, ` (Inhalt ${bytes(s.logical)}${s.used ? ', Faktor ' + (s.logical / s.used).toFixed(1).replace('.', ',') : ''})`) : null),
          h('dt', {}, 'Backups'), h('dd', {}, num(s.snapshots), s.unplanned ? h('span', { class: 'muted' }, ` (${num(s.unplanned)} ohne Plan)`) : null),
          h('dt', {}, 'Pläne'), h('dd', {}, num(s.plans))))
        : h('div', { class: 'callout bad' }, icon('alert'), s.error || 'nicht erreichbar'),
      h('details', { class: 'store-plans', open: s.id === selected },
        h('summary', {}, 'Zugeordnete Backup-Pläne · ' + assigned(s).length),
        assigned(s).map(({ plan }) => h('div', {}, h('a', { href: '#/plans?selected=' + plan.id }, plan.name), plan.enabled ? '' : ' · pausiert')),
        s.online && can('admin') && h('a', { class: 'btn small', href: '#/plans/new?store=' + s.id }, icon('plus'), 'Neuer Plan für diesen Speicherort')),
      can('admin') ? h('div', { class: 'actions' },
        !s.is_default && s.online ? h('button', { class: 'btn small', onclick: () => act(() => api('PUT', '/api/storages/' + s.id, { is_default: true }), 'Neuer Standard-Speicherort') }, 'Als Standard') : null,
        h('button', { class: 'btn small', onclick: () => renameDialog(s) }, 'Umbenennen'),
        s.online && list.some((o) => o.id !== s.id && o.unplanned > 0) ? h('button', { class: 'btn small', title: 'Backups, die zu keinem Plan gehören (von Hand gestartet oder Plan gelöscht)',
          onclick: () => confirmBox('Backups ohne Plan verschieben', `${num(list.filter((o) => o.id !== s.id).reduce((n, o) => n + o.unplanned, 0))} Backups ohne Plan werden nach „${s.name}“ verschoben und dort geprüft. Der alte Speicherort wird bei der nächsten Bereinigung freigegeben.`, 'Verschieben', () => api('POST', '/api/plans/0/move', { to: s.id })) }, 'Backups ohne Plan hierher') : null,
        !s.is_default ? h('button', { class: 'btn small danger-o', disabled: s.snapshots > 0 || s.plans > 0, title: s.snapshots || s.plans ? 'Erst Pläne umstellen und Backups verschieben' : '', onclick: () => confirmBox('Speicherort entfernen', `„${s.name}“ wird aus Bastion entfernt. Die Dateien im Ordner bleiben unangetastet.`, 'Entfernen', () => api('DELETE', '/api/storages/' + s.id), true) }, icon('trash'), 'Entfernen') : null) : null))),
    fold('Speicherdetails', h('p', {}, 'AES-256 · Deduplizierung je Speicherort. Zum Verschieben den Speicherort im Backup-Plan ändern.')));
}

function renameDialog(s) {
  const inp = h('input', { value: s.name });
  modal('Speicherort umbenennen', field('Name', inp), h('button', { class: 'btn primary', onclick: () => { closeModal(); act(() => api('PUT', '/api/storages/' + s.id, { name: inp.value }), 'Gespeichert'); } }, 'Speichern'));
}

function storageDialog() {
  let kind = 'local';
  const pathIn = h('input', { name: 'path', placeholder: 'D:\\BastionBackups', class: 'mono' });
  const browser = h('div', { class: 'folder-browser' });
  const smbFields = h('div', { class: 'hidden' },
    h('div', { class: 'form-grid' }, field('Benutzer', h('input', { name: 'username', placeholder: 'NAS\\backup' })), field('Passwort', h('input', { name: 'password', type: 'password' }))));
  const browse = async (p) => {
    try {
      const r = await api('GET', '/api/storages/browse?path=' + encodeURIComponent(p || ''));
      browser.replaceChildren(
        h('div', { class: 'fb-head' }, r.path ? h('button', { class: 'btn small', onclick: () => browse(r.parent || '') }, '‹ zurück') : null, h('span', { class: 'mono small' }, r.path || 'Laufwerke'),
          r.path ? h('span', { class: 'small muted' }, ` · ${bytes(r.free)} frei`) : null),
        h('div', { class: 'fb-list' }, r.entries.length ? r.entries.map((e) => h('button', { type: 'button', class: 'fb-item', onclick: () => { pathIn.value = e.path; browse(e.path); } },
          icon(r.path ? 'folder' : 'hdd'), h('span', {}, e.name, e.label ? ` (${e.label})` : ''), e.total ? h('span', { class: 'small muted' }, `${bytes(e.free)} frei von ${bytes(e.total)}`) : null))
          : h('div', { class: 'muted small pad' }, 'Keine Unterordner. Ein neuer Ordnername kann im Pfad ergänzt werden – er wird angelegt.')));
    } catch (e) { browser.replaceChildren(h('div', { class: 'callout bad' }, e.message)); }
  };
  browse('');
  const kindBtn = (k, ic, t) => h('button', { type: 'button', class: 'choice' + (k === kind ? ' active' : ''), onclick: (e) => {
    kind = k; e.currentTarget.parentNode.querySelectorAll('.choice').forEach((c) => c.classList.remove('active')); e.currentTarget.classList.add('active');
    smbFields.classList.toggle('hidden', k !== 'smb'); browser.classList.toggle('hidden', k !== 'local'); pathIn.placeholder = k === 'smb' ? '\\\\nas\\backup\\bastion' : 'D:\\BastionBackups';
  } }, icon(ic), h('b', {}, t));
  const form = h('form', { onsubmit: (e) => e.preventDefault() },
    h('div', { class: 'choices' }, kindBtn('local', 'hdd', 'Laufwerk / Ordner'), kindBtn('smb', 'link', 'Netzwerkfreigabe (SMB/NAS)')),
    field('Name', h('input', { name: 'name', placeholder: 'z. B. Backup-Platte D:' })),
    field('Pfad', pathIn), browser, smbFields);
  modal('Speicherort hinzufügen', form, h('button', { class: 'btn primary', onclick: async () => {
    const f = formData(form);
    if (!f.name) f.name = f.path;
    try { await api('POST', '/api/storages', { ...f, kind }); closeModal(); toast('Speicherort angelegt'); window.dispatchEvent(new Event('bastion-refresh')); } catch (e) { toast(e.message, true); }
  } }, icon('check'), 'Anlegen'), true);
}

// ---------- Aufträge ----------
export async function pageJobs(query = '') {
  const params = new URLSearchParams(query);
  const status = params.get('status') || 'active';
  const filter = new URLSearchParams({ limit: '300' });
  if (status !== 'all') filter.set('status', status);
  for (const key of ['agent', 'type']) if (params.get(key)) filter.set(key, params.get(key));
  // Local calendar days, including the last day even across DST changes.
  for (const key of ['from', 'until']) {
    const value = params.get(key);
    if (!value) continue;
    const day = new Date(value + 'T00:00:00');
    if (!Number.isFinite(day.getTime())) continue;
    if (key === 'until') day.setDate(day.getDate() + 1);
    filter.set(key, day.getTime() / 1000);
  }
  const [jobs, agents] = await Promise.all([api('GET', '/api/jobs?' + filter), api('GET', '/api/agents')]);
  const select = (name, label, entries) => field(label, h('select', { name },
    entries.map(([value, text]) => h('option', { value, selected: value === params.get(name) }, text))));
  const navigate = next => { location.hash = '#/jobs?' + next; };
  const submit = e => {
    e.preventDefault();
    const next = new URLSearchParams({ status });
    const data = new FormData(e.target);
    if (data.get('until') && data.get('from') > data.get('until')) return toast('Das Enddatum liegt vor dem Startdatum.', true);
    for (const [k, v] of data) if (v) next.set(k, v);
    navigate(next);
  };
  const tab = (v, t) => h('button', { class: v === status ? 'active' : '', onclick: () => {
    const next = new URLSearchParams(params);
    next.set('status', v);
    navigate(next);
  } }, t);
  const matches = j => (!filter.has('agent') || j.agent_id === filter.get('agent')) &&
    (!filter.has('type') || j.type === filter.get('type')) &&
    (!filter.has('from') || j.created >= Number(filter.get('from'))) &&
    (!filter.has('until') || j.created < Number(filter.get('until'))) &&
    (status === 'all' || (status === 'active' ? ['queued', 'running', 'waiting'].includes(j.status) : j.status === status));
  return h('div', {},
    pageHead('Aufträge', status === 'active' ? 'Laufende und eingeplante Vorgänge · Fortschritt wird live aktualisiert' : 'Auftrag öffnen, um Meldungen und Protokoll zu prüfen'),
    card(null, h('div', { class: 'tabs job-tabs' }, tab('active', 'Aktiv'), tab('all', 'Alle'), tab('failed', 'Fehlgeschlagen'), tab('success', 'Erfolgreich'), tab('canceled', 'Abgebrochen')),
      h('form', { class: 'job-filters', onsubmit: submit },
        select('agent', 'Maschine', [['', 'Alle Maschinen'], ...agents.map(a => [a.id, a.hostname + (a.removed ? ' (entfernt)' : '')])]),
        select('type', 'Auftragstyp', [['', 'Alle Typen'], ...Object.entries(jobText)]),
        field('Erstellt ab', h('input', { type: 'date', name: 'from', value: params.get('from') || '' })),
        field('Bis einschließlich', h('input', { type: 'date', name: 'until', value: params.get('until') || '' })),
        h('div', { class: 'actions' }, h('button', { class: 'btn primary' }, 'Filtern'),
          h('button', { class: 'btn', type: 'button', onclick: () => navigate(new URLSearchParams({ status })) }, 'Zurücksetzen'))),
      jobs.length === 300 ? h('p', { class: 'small muted' }, 'Letzte 300 Treffer · Für ältere Aufträge Zeitraum eingrenzen.') : null,
      jobTable(jobs, { live: true, filter: matches, empty: filter.size > (status === 'all' ? 1 : 2) ? 'Keine Treffer für diese Filter' : status === 'active' ? 'Gerade läuft nichts' : 'Keine Aufträge' })));
}

function jobAdvice(j) {
  const rules = [
    [/Start nicht bestätigt|Gastagent|Heartbeat/i, 'Prüfe, ob QEMU-Gastagent oder Hyper-V-Integrationsdienste im Backup aktiv sind. Ohne Rückmeldung ist der Start nicht nachgewiesen.'],
    [/Bereinigung fehlgeschlagen/i, 'Prüfe die im Protokoll genannte Testkopie auf dem Zielhost. Kontrolliere ihre Identität vor einer manuellen Bereinigung.'],
    [/keine leere|nicht leer/i, 'Prüfe die Zuordnung der Zielplatte. Verwende für die Wiederherstellung eine neue, leere virtuelle Festplatte.'],
    [/kein Datenträger|startplatte/i, 'Prüfe Größe und Controller der Zielplatte sowie die Speichertreiber im Rettungssystem.'],
    [/Rettungssystem.*Ergebnis|VM ist aus/i, 'Prüfe die VM-Konsole, den verfügbaren Arbeitsspeicher und das Startmedium. Kontrolliere vor einem neuen Versuch den Zustand der Ziel-VM.'],
    [/no space|speicherplatz|disk full|quota/i, 'Prüfe freien Speicherplatz und Kontingente auf der Quelle und am Speicherort.'],
    [/permission denied|access denied|zugriff verweigert|berechtigung/i, 'Prüfe die Rechte des Dienstkontos auf Quelle und Ziel sowie die hinterlegten Zugangsdaten.'],
    [/zertifikat|certificate|x509/i, 'Prüfe Uhrzeit, Server-Adresse und Zertifikatsfingerabdruck des Agents.'],
    [/VSS|Schattenkopie/i, 'Prüfe die VSS-Writer, den freien Speicher und das Windows-Ereignisprotokoll der Quelle.'],
    [/Speicherort|repository/i, 'Prüfe die Erreichbarkeit und Schreibrechte des Speicherorts im Backup-Plan.'],
    [/verbindung|connection|timeout|zeitüberschreitung|nicht mehr gemeldet|neu gestartet|network|broken pipe|unexpected eof|no route|nicht abgeholt/i, 'Prüfe den Agent-Dienst, den letzten Kontakt und die Netzwerkverbindung zum Server.'],
    [/Plan|Ziel dieses Plans/i, 'Prüfe, ob der Plan noch existiert und die Maschine weiterhin zugeordnet ist.'],
  ];
  return rules.find(([pattern]) => pattern.test(j.message))?.[1] ||
    'Prüfe den letzten Protokolleintrag und die Dienstprotokolle zum Fehlerzeitpunkt.';
}

function throughput(j) {
  if (j.status !== 'running' || !j.rates?.length || j.type === 'verify') return null;
  const peak = Math.max(...j.rates.map(x => x.rate));
  const unit = peak >= 1048576 ? 1048576 : peak >= 1024 ? 1024 : 1;
  const time = x => new Date(x.at).toLocaleTimeString('de-DE');
  const data = j.rates.map(x => ({ label: time(x), short: ' ', value: Math.round(x.rate / unit * 100) / 100 }));
  return h('div', { class: 'job-throughput' },
    h('div', { class: 'row-between' }, h('strong', {}, 'Durchsatz'), h('span', { class: 'small muted' }, time(j.rates[0]) + ' – ' + time(j.rates.at(-1)))),
    barChart(data, [{ key: 'value', cls: 'ok', label: unit === 1048576 ? 'MiB/s' : unit === 1024 ? 'KiB/s' : 'B/s' }], 100));
}

export async function pageJob(id) {
  let j;
  const head = h('div');
  const logBox = h('pre', { class: 'log' });
  const render = () => {
    const active = ['queued', 'running', 'waiting'].includes(j.status);
    head.replaceChildren(
      pageHead(`${jobText[j.type] || j.type} #${j.id}`, h('span', {}, j.agent_id ? h('a', { href: '#/agents/' + j.agent_id }, j.hostname) : 'Server', j.plan_name ? ` · Plan ${j.plan_name}` : '', ` · gestartet von ${j.created_by || '–'}`),
        can('operator') && j.type === 'backup' && j.status === 'failed' && !j.retry_id && !j.snapshot_id && !j.cancel ?
          h('button', { class: 'btn primary', onclick: () => confirmBox('Backup erneut starten?',
            'Ein neuer Auftrag für ' + j.hostname + (j.plan_id ? ' mit den aktuellen Planeinstellungen' : '') + ' wird eingeplant.', 'Erneut starten', async () => {
              const result = await api('POST', '/api/jobs/' + id + '/retry');
              location.hash = '#/jobs/' + result.job_id;
            }) }, icon('refresh'), 'Backup wiederholen') : null,
        can('operator') && active && !j.cancel ? h('button', { class: 'btn danger-o', onclick: () => act(() => api('POST', `/api/jobs/${id}/cancel`), 'Abbruch angefordert', () => {}) }, icon('x'), 'Abbrechen') : null),
      card(null,
        h('div', { class: 'stats-row' },
          h('div', {}, h('div', { class: 'kpi-l' }, 'Status'), badge(j.status)),
          h('div', {}, h('div', { class: 'kpi-l' }, 'Erstellt'), dt(j.created)),
          h('div', {}, h('div', { class: 'kpi-l' }, 'Dauer'), j.started ? dur((j.finished || Date.now() / 1000) - j.started) : '–'),
          h('div', {}, h('div', { class: 'kpi-l' }, 'Daten'), `${num(j.files)} / ${bytes(j.bytes)}`),
          j.speed ? h('div', {}, h('div', { class: 'kpi-l' }, 'Tempo'), bytes(j.speed) + '/s') : null,
          j.eta ? h('div', {}, h('div', { class: 'kpi-l' }, 'Restzeit'), dur(j.eta)) : null,
          j.snapshot_id ? h('div', {}, h('div', { class: 'kpi-l' }, 'Backup'), h('a', { href: '#/snapshots/' + j.snapshot_id }, 'öffnen')) : null),
        j.retry_of ? h('p', {}, 'Wiederholung von ', h('a', { href: '#/jobs/' + j.retry_of }, 'Auftrag #' + j.retry_of)) : null,
        j.retry_id ? h('p', {}, 'Folgeauftrag: ', h('a', { href: '#/jobs/' + j.retry_id }, 'Auftrag #' + j.retry_id)) : null,
        j.status === 'running' && j.updated ? h('p', { class: 'small muted' }, 'Letzte Rückmeldung ', dt(j.updated), j.cancel ? ' · Abbruch angefordert' : '') : null,
        j.status === 'queued' && j.not_before ? h('p', {}, 'Frühester Start ', dt(j.not_before)) : null,
        // a queued job says why it has not started (machine offline, limit, cleanup)
        j.status === 'queued' && j.message ? h('div', { class: 'callout warn' }, icon('alert'), h('span', {}, j.message)) : null,
        active ? h('div', { class: 'big-progress' }, progress(j.percent), h('div', { class: 'row-between small muted' }, h('span', {}, j.status === 'queued' ? '' : j.message), h('b', {}, Math.round(j.percent) + ' %'))) : h('p', { class: j.status === 'failed' ? 'callout bad' : 'msg' }, j.message || (j.status === 'failed' ? 'Der Auftrag ist fehlgeschlagen. Weitere Hinweise stehen im Protokoll.' : '')),
        j.type === 'test_vm' && j.params?.snapshot_id ? h('p', { class: 'small' }, 'Getestete VM: ', j.params.volume, ' · ', h('a', { href: '#/snapshots/' + j.params.snapshot_id }, j.params.snapshot_id)) : null,
        throughput(j),
        j.status === 'failed' ? h('div', { class: 'callout' }, icon('life'), h('span', {}, h('strong', {}, 'Nächster Schritt · '), jobAdvice(j))) : null,
        j.type === 'restore_image' && j.status === 'waiting' && (j.message || '').includes('Code') ? h('div', { class: 'callout' }, icon('life'), 'Maschine vom Rettungsmedium starten und den Code eingeben – oder im Rettungssystem anmelden und das Backup auswählen.') : null),
      ...(j.restore ? [restoreCard(j.restore)] : []));
    logBox.textContent = j.log || 'Noch keine Einträge';
  };
  // Subscribe before the first fetch. Coalesce events during a request so
  // the last status change (including completion) always gets a fresh log.
  let pending = false;
  let dirty = false;
  async function refresh() {
    if (pending) { dirty = true; return; }
    pending = true;
    try {
      j = await api('GET', '/api/jobs/' + id);
      render();
      logBox.scrollTop = logBox.scrollHeight;
    } catch (e) {
      if (!j) throw e;
      toast(e.message, true);
    } finally {
      pending = false;
      if (dirty && j) {
        dirty = false;
        void refresh();
      }
    }
  }
  const unsubscribe = onPage('job', (x) => {
    if (String(x.id) === String(id)) return refresh();
  });
  try { await refresh(); } catch (e) { unsubscribe(); throw e; }
  return h('div', {}, head, card('Protokoll', logBox));
}
