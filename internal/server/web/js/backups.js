// Backups: alle Backups aller Rechner an einer Stelle – nach Rechner
// zusammengefasst oder als Liste, mit Filtern nach Art und Herkunft.
import { h, api, icon, bytes, num, dt, ago, badge, card, pageHead, kpi, can, table } from './lib.js';
import { restoreImageDialog } from './pages-machines.js';

let search = ''; // survives the refreshes; the rest of the view lives in the URL

const kinds = [['', 'Alle'], ['image', 'Systemabbilder'], ['files', 'Dateien'], ['vm', 'VMs'], ['imported', 'Importiert']];
const kindBadge = (s) => s.kind === 'image' ? badge('info', 'Systemabbild') : s.kind === 'vm' ? badge('info', 'VM') : badge('', 'Dateien');
const lower = (s) => (s || '').toLowerCase();

function link(p) {
  const q = new URLSearchParams(Object.entries(p).filter(([, v]) => v));
  return '#/backups' + (q.toString() ? '?' + q : '');
}

function origin(s) {
  if (s.imported) return badge('info', s.imported + '-Import');
  return s.plan_name ? h('span', {}, s.plan_name) : h('span', { class: 'muted' }, 'manuell');
}

function checked(s) {
  if (s.verified) return h('span', { title: `Restore-Prüfung ${dt(s.verified)}: ${s.verify_msg || ''}` }, badge(s.verify_ok ? 'ok' : 'bad', s.verify_ok ? 'geprüft' : 'Prüfung fehlgeschlagen'));
  return null;
}

export async function pageBackups(query) {
  const p = new URLSearchParams(query || '');
  const want = { kind: p.get('kind') || (p.get('source') ? 'imported' : ''), agent: p.get('agent') || '', list: p.get('view') === 'list' || !!p.get('agent') };
  const [all, agents] = await Promise.all([api('GET', '/api/snapshots'), api('GET', '/api/agents')]);
  const agentByID = new Map(agents.map((a) => [a.id, a]));
  const byKind = (s) => !want.kind || (want.kind === 'imported' ? !!s.imported : s.kind === want.kind);
  const snaps = all.filter(byKind);

  // Kennzahlen über alle Backups, nicht nur die gefilterten
  const machines = new Set(all.map((s) => s.agent_id));
  const newest = all.reduce((t, s) => Math.max(t, s.time), 0);
  const kpis = h('div', { class: 'grid kpis' },
    kpi('hdd', 'Backups', num(all.length), `von ${num(machines.size)} Rechner${machines.size === 1 ? '' : 'n'}`),
    kpi('db', 'Gesicherte Daten', bytes(all.reduce((n, s) => n + (s.bytes || 0), 0)), 'Summe der Backup-Größen'),
    kpi('calendar', 'Neuestes Backup', newest ? ago(newest) : '–', newest ? dt(newest) : ''));

  const chips = h('div', { class: 'chips' }, kinds.map(([k, label]) => h('a', { class: 'chip' + (want.kind === k ? ' active' : ''), href: link({ kind: k, agent: want.agent, view: want.list ? 'list' : '' }) },
    label, ' ', h('span', { class: 'muted' }, num(k ? all.filter((s) => (k === 'imported' ? !!s.imported : s.kind === k)).length : all.length)))));
  const viewTabs = h('div', { class: 'tabs' },
    h('button', { class: want.list ? '' : 'active', onclick: () => { location.hash = link({ kind: want.kind }); } }, icon('monitor'), 'Nach Rechner'),
    h('button', { class: want.list ? 'active' : '', onclick: () => { location.hash = link({ kind: want.kind, view: 'list' }); } }, icon('list'), 'Alle Backups'));
  const input = h('input', { type: 'search', 'aria-label': 'Suchen', placeholder: want.list ? 'Rechner oder Plan suchen …' : 'Rechner suchen …', value: search });
  const body = h('div', {});
  const agentChip = want.agent ? h('a', { class: 'chip active', href: link({ kind: want.kind, view: 'list' }), title: 'Filter entfernen' },
    'Rechner: ' + (agentByID.get(want.agent)?.hostname || want.agent), ' ', icon('x')) : null;

  const render = () => {
    const q = lower(search.trim());
    if (want.list) {
      const rows = snaps.filter((s) => (!want.agent || s.agent_id === want.agent) && (!q || lower([s.hostname, s.plan_name, s.imported].join(' ')).includes(q)));
      body.replaceChildren(listView(rows));
    } else {
      body.replaceChildren(machineView(snaps, agentByID, q, want));
    }
  };
  input.oninput = () => { search = input.value; render(); };
  render();

  return h('div', {},
    pageHead('Backups', 'Alle Backups aller Rechner – auch die aus Acronis importierten.',
      can('admin') ? h('a', { class: 'btn', href: '#/acronis' }, icon('download'), 'Aus Acronis importieren') : null),
    kpis,
    card(null, viewTabs,
      h('div', { class: 'toolbar' }, h('div', { class: 'search grow' }, icon('search'), input), agentChip, chips),
      body));
}

function machineView(snaps, agentByID, q, want) {
  const groups = new Map();
  for (const s of snaps) {
    if (!groups.has(s.agent_id)) groups.set(s.agent_id, []);
    groups.get(s.agent_id).push(s); // newest first: the API sorts by time
  }
  const rows = [...groups.entries()]
    .map(([id, list]) => ({ id, list, agent: agentByID.get(id), host: list[0].hostname }))
    .filter((g) => !q || lower(g.host).includes(q))
    .sort((x, y) => y.list[0].time - x.list[0].time);
  if (!rows.length) return h('div', { class: 'empty' }, snaps.length ? 'Kein Rechner passt zur Suche.' : 'Noch keine Backups.');
  return h('div', { class: 'acr-list' }, rows.map((g) => {
    const last = g.list[0];
    const kindsOf = [...new Set(g.list.map((s) => s.kind))];
    const imported = g.list.filter((s) => s.imported).length;
    return h('div', { class: 'acr-row' },
      h('div', { class: 'acr-ic' }, icon(g.agent?.vm ? 'vm' : 'monitor')),
      h('div', { class: 'acr-main' },
        h('div', { class: 'acr-name' }, h('a', { href: '#/agents/' + g.id }, g.host),
          g.agent?.imported ? badge('', 'ohne Agent') : null, g.agent?.removed ? badge('canceled', 'entfernt') : null),
        h('div', { class: 'small muted' }, [
          `${num(g.list.length)} Backup${g.list.length === 1 ? '' : 's'}`,
          kindsOf.map((k) => ({ image: 'Systemabbild', vm: 'VM', files: 'Dateien' }[k] || k)).join(', '),
          imported ? `${num(imported)} importiert` : '',
          bytes(g.list.reduce((n, s) => n + (s.bytes || 0), 0)),
        ].filter(Boolean).join(' · '))),
      h('div', { class: 'acr-when' }, h('div', {}, dt(last.time)), h('div', { class: 'small muted' }, 'neuestes · ' + ago(last.time))),
      h('div', { class: 'acr-act' },
        h('a', { class: 'btn small', href: link({ kind: want.kind, agent: g.id, view: 'list' }) }, icon('list'), 'Backups anzeigen')));
  }));
}

function listView(rows) {
  const max = 300;
  const shown = rows.slice(0, max);
  const tbl = table([
    ['Zeitpunkt', (s) => h('a', { href: '#/snapshots/' + s.id }, dt(s.time))],
    ['Rechner', (s) => h('a', { href: '#/agents/' + s.agent_id, onclick: (e) => e.stopPropagation() }, s.hostname)],
    ['Art', kindBadge],
    ['Herkunft', origin],
    ['Größe', (s) => bytes(s.bytes), 'right'],
    ['', (s) => h('span', { class: 'actions' },
      s.keep ? h('span', { class: 'badge ok', title: 'Wird von der Aufbewahrung nicht gelöscht' }, icon('pin')) : null,
      checked(s),
      h('a', { class: 'btn small', href: '#/snapshots/' + s.id, onclick: (e) => e.stopPropagation() }, icon('search'), 'Öffnen'),
      can('admin') && s.kind === 'image' ? h('button', { class: 'btn small', onclick: (e) => { e.stopPropagation(); restoreImageDialog(s, { id: s.agent_id, hostname: s.hostname }); } }, icon('restore'), 'Wiederherstellen') : null), 'right'],
  ], shown, { stack: true, onclick: (s) => { location.hash = '#/snapshots/' + s.id; }, empty: 'Keine Backups für diese Auswahl.' });
  return h('div', {}, tbl, rows.length > max ? h('p', { class: 'small muted' }, `Die neuesten ${num(max)} von ${num(rows.length)} Backups – mit der Suche oder einem Rechner eingrenzen.`) : null);
}
