import { h, api, icon, bytes, num, dt, badge, card, pageHead, can, table, pager } from './lib.js';
import { pageRange, machineLabel, platform } from './fleet.js';
import { restoreImageDialog } from './pages-machines.js';

const types = { image: 'Systemabbild', files: 'Dateien', vm: 'VM' };
const collator = new Intl.Collator('de', { numeric: true, sensitivity: 'base' });
const label = s => types[s.kind] || s.kind;
const source = s => s.imported ? s.imported + '-Import' : s.plan_name || 'Manuell';
const sum = rows => rows.reduce((total, s) => total + (s.bytes || 0), 0);
const url = values => {
  const params = new URLSearchParams(Object.entries(values).filter(([, value]) => value));
  return '#/backups' + (params.size ? '?' + params : '');
};

function grouped(snaps) {
  const groups = new Map();
  for (const s of snaps) {
    if (!groups.has(s.agent_id)) groups.set(s.agent_id, []);
    groups.get(s.agent_id).push(s);
  }
  return [...groups.values()].map(list => {
    const latest = list.reduce((a, b) => a.time >= b.time ? a : b);
    const imports = list.filter(s => s.imported).length;
    return {
      ...latest, count: list.length, bytes: sum(list),
      format: [...new Set(list.map(label))].sort(collator.compare).join(', '),
      origin: !imports ? 'Bastion' : imports === list.length ? [...new Set(list.map(source))].join(', ') : imports + ' importiert',
    };
  });
}

function summary(snaps, machines, list) {
  const newest = snaps.reduce((t, s) => Math.max(t, s.time), 0);
  const metric = (symbol, text, value) => h('div', { class: 'machine-metric' },
    h('span', {}, icon(symbol)), h('div', {}, h('div', { class: 'small muted' }, text), h('strong', {}, value)));
  return h('section', { class: 'card machine-summary backup-totals', 'aria-label': 'Gesamtbestand' },
    metric('hdd', 'Backups', num(snaps.length)),
    list ? metric('download', 'Importiert', num(snaps.filter(s => s.imported).length)) : metric('monitor', 'Maschinen', num(machines)),
    metric('db', 'Gesicherte Daten', bytes(sum(snaps))), metric('calendar', 'Neuestes Backup', newest ? dt(newest) : '–'));
}

function actions(s) {
  const title = dt(s.time) + ' · ' + s.host;
  return h('div', { class: 'archive-actions', onclick: e => e.stopPropagation() },
    s.keep ? h('span', { title: 'Aufbewahrung geschützt' }, icon('pin')) : null,
    h('a', { class: 'icon-btn', href: '#/snapshots/' + s.id, title: 'Durchsuchen', 'aria-label': 'Durchsuchen · ' + title }, icon('search')),
    can('admin') && s.kind === 'image' ? h('button', { class: 'icon-btn', title: 'Wiederherstellen',
      'aria-label': 'Wiederherstellen · ' + title, onclick: () => restoreImageDialog(s, { id: s.agent_id, hostname: s.hostname }) }, icon('restore')) : null);
}

export async function pageBackups(query) {
  const p = new URLSearchParams(query);
  const [all, agents] = await Promise.all([api('GET', '/api/snapshots'), api('GET', '/api/agents')]);
  const byID = new Map(agents.map(a => [a.id, a]));
  const names = new Map();
  const data = all.map(s => {
    const host = machineLabel(s.hostname && s.hostname !== '?' ? s.hostname : byID.get(s.agent_id)?.hostname, s.agent_id);
    const name = host.toLowerCase();
    if (!names.has(name)) names.set(name, new Set());
    names.get(name).add(s.agent_id);
    const search = [host, s.agent_id, ...(byID.get(s.agent_id)?.ips || []), source(s)].join(' ').toLowerCase();
    return { ...s, host, search, format: label(s), origin: source(s) };
  });
  const agent = p.get('agent');
  const list = !!agent || p.get('view') === 'list';
  const state = {
    q: p.get('q') || '', kind: Object.hasOwn(types, p.get('kind')) ? p.get('kind') : '',
    origin: p.get('source') || p.get('kind') === 'imported' ? 'imported' :
      ['local', 'imported'].includes(p.get('origin')) ? p.get('origin') : '',
    size: [50, 100].includes(+p.get('size')) ? +p.get('size') : 25,
    page: +p.get('page') || 1, sort: p.get('sort') || 'time', order: p.get('order') === 'asc' ? 'asc' : 'desc',
  };
  const path = (view, id) => url({ view, agent: id, kind: state.kind, origin: state.origin, q: state.q,
    size: state.size === 25 ? null : state.size, sort: id || ['count', 'host'].includes(state.sort) ? null : state.sort,
    order: id || ['count', 'host'].includes(state.sort) ? null : state.order });
  const destination = row => list ? '#/snapshots/' + row.id : path('list', row.agent_id);
  const machine = row => {
    const a = byID.get(row.agent_id);
    const [symbol, system] = a ? platform(a) : ['monitor', 'Maschine'];
    const duplicate = names.get(row.host.toLowerCase()).size > 1;
    return h('div', { class: 'archive-name' },
      h('span', { class: 'platform', title: system }, icon(symbol, 'platform-' + symbol)),
      h('div', {}, h('a', { href: '#/agents/' + row.agent_id, onclick: e => e.stopPropagation(), title: row.agent_id }, row.host),
        duplicate ? h('small', { class: 'muted' }, 'ID ' + row.agent_id) : null),
      a?.removed ? badge('canceled', 'Entfernt') : a?.imported ? badge('', 'Ohne Agent') : null);
  };
  const timestamp = row => h('a', { class: 'archive-date', href: destination(row) }, dt(row.time));
  const verification = s => s.verified
    ? h('span', { title: dt(s.verified) + ' · ' + (s.verify_msg || '') },
      badge(s.verify_ok ? 'ok' : 'bad', s.verify_ok ? 'Geprüft' : 'Prüffehler'))
    : h('span', { class: 'muted', title: 'Noch nicht geprüft' }, '–');
  const columns = [
    ...(list ? [['time', 'Zeitpunkt', timestamp], ['host', 'Computername', machine]] :
      [['host', 'Maschine', machine], ['count', 'Backups', row => num(row.count), 'right']]),
    ['format', 'Art', row => row.format],
    ['origin', list ? 'Plan / Herkunft' : 'Herkunft', row => h('span', { class: 'muted' }, row.origin)],
    ['bytes', 'Größe', row => bytes(row.bytes), 'right'],
    list ? [null, 'Prüfung', verification] :
      ['time', 'Letztes Backup', row => h('a', { href: destination(row) }, dt(row.time))],
  ];
  if (!columns.some(([key]) => key === state.sort)) {
    state.sort = 'time';
    state.order = 'desc';
  }
  const results = h('div', { class: 'backup-results' });
  const tabs = h('div', { class: 'tabs' });
  const input = h('input', { type: 'search', placeholder: 'Maschine, IP oder Plan suchen …', 'aria-label': 'Backups suchen', value: state.q });
  const select = (key, options) => h('select', { 'aria-label': options[0][1], onchange: e => {
    state[key] = e.target.value;
    update();
  } }, options.map(([value, name]) => h('option', { value, selected: state[key] === value }, name)));
  const kind = select('kind', [['', 'Alle Arten'], ['image', 'Systemabbilder'], ['files', 'Dateien'], ['vm', 'VMs']]);
  const origin = select('origin', [['', 'Alle Quellen'], ['local', 'Bastion'], ['imported', 'Importiert']]);
  const clear = h('button', { class: 'btn', onclick: () => {
    input.value = state.q = kind.value = state.kind = origin.value = state.origin = '';
    update();
  } }, 'Zurücksetzen');
  input.oninput = () => { state.q = input.value; update(); };

  function update(page = 1, size = state.size) {
    state.page = page;
    state.size = size;
    render();
    history.replaceState(null, '', url({ ...state, view: list ? 'list' : '', agent, size: size === 25 ? null : size, page: page === 1 ? null : page }));
  }
  function sort(key) {
    const desc = key === state.sort ? state.order === 'asc' : ['time', 'count', 'bytes'].includes(key);
    state.sort = key;
    state.order = desc ? 'desc' : 'asc';
    update();
    results.querySelector('[aria-sort] button')?.focus({ preventScroll: true });
  }
  function render() {
    const words = state.q.trim().toLowerCase().split(/\s+/);
    const matches = data.filter(s => (!agent || s.agent_id === agent) && (!state.kind || state.kind === s.kind) &&
      (!state.origin || (state.origin === 'imported') === !!s.imported) && words.every(w => s.search.includes(w)));
    const rows = list ? matches : grouped(matches);
    const key = state.sort;
    rows.sort((a, b) => {
      const diff = typeof a[key] === 'number' ? a[key] - b[key] : collator.compare(a[key], b[key]);
      return (state.order === 'asc' ? diff : -diff) || b.time - a.time || collator.compare(a.host, b.host) || collator.compare(a.id, b.id);
    });
    const range = pageRange(rows.length, state.page, state.size);
    const count = list ? (rows.length === 1 ? 'Backup' : 'Backups') : (rows.length === 1 ? 'Maschine' : 'Maschinen');
    clear.hidden = !(state.q || state.kind || state.origin);
    tabs.replaceChildren(...[['', 'monitor', 'Nach Maschine'], ['list', 'list', 'Alle Backups']].map(([view, symbol, name]) =>
      h('a', { href: path(view), 'aria-current': !!view === list && !agent ? 'page' : null }, icon(symbol), name)),
      agent ? h('a', { class: 'selected-agent', href: path('list'), title: 'Maschinenfilter entfernen' },
        byID.get(agent)?.hostname || agent, icon('x')) : '',
      h('span', { class: 'archive-count muted small', role: 'status' }, num(rows.length) + ' ' + count));
    const cols = columns.map(([id, title, cell, cls]) => [
      !id ? title : h('button', { class: 'sort-heading', onclick: () => sort(id) }, title, icon('down', key === id && state.order === 'asc' ? 'ascending' : '')), cell, cls,
    ]);
    cols.push([list ? 'Aktionen' : '', list ? actions : row => h('a', { href: destination(row), class: 'archive-open',
      title: 'Backups anzeigen', 'aria-label': 'Backups anzeigen · ' + row.host }, icon('down')), 'right']);
    const grid = table(cols, rows.slice(range.start, range.end), { onclick: row => location.hash = destination(row),
      empty: all.length ? 'Keine Treffer für diese Auswahl' : 'Noch keine Backups' });
    grid.querySelectorAll('th')[columns.findIndex(([id]) => id === key)]?.setAttribute('aria-sort', state.order === 'asc' ? 'ascending' : 'descending');
    results.replaceChildren(grid);
    if (rows.length > 25 || (state.size !== 25 && rows.length)) results.append(pager(range, rows.length, state.size, (next, count) => {
      update(next, count);
      results.scrollIntoView({ block: 'start' });
    }));
  }
  render();
  return h('div', { class: 'archive-page' },
    pageHead('Backups', null, can('admin') ? h('a', { class: 'btn', href: '#/acronis' }, icon('download'), 'Aus Acronis importieren') : null),
    summary(all, new Set(all.map(s => s.agent_id)).size, list),
    card(null, tabs, h('div', { class: 'archive-tools' }, h('div', { class: 'search' }, icon('search'), input), kind, origin, clear), results));
}
