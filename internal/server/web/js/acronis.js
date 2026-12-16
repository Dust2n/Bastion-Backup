// Acronis-Import: Quellen (Freigaben mit .tibx-Archiven) durchsuchen und
// einzelne Archive und Zeitpunkte gezielt als Image-Backup übernehmen.
import {
  h, api, icon, bytes, num, dt, ago, badge, toast, act, table, modal, closeModal, confirmBox, field, pageHead, card, onPage,
} from './lib.js';
import { importDialog } from './pages-machines.js';

// selection survives the refreshes of the page
const picked = new Map(); // archive path -> backup id
const chosen = new Map(); // archive path -> backup id shown in the select
const filters = new Map(); // source id -> filter text

const lower = (s) => (s || '').toLowerCase();
const kindText = { full: 'voll', incremental: 'inkrementell', differential: 'differenziell' };

function volumesText(a) {
  if (!a.volumes?.length) return '';
  return a.volumes.map((v) => (v.letter ? v.letter + ': ' : (v.label ? v.label + ' ' : '')) + bytes(v.size) + (v.fs ? ' ' + v.fs.toUpperCase() : '')).join(' · ');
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
  return h('div', {},
    pageHead('Acronis-Import', 'Backups aus Acronis-Archiven (.tibx) übernehmen – gezielt pro Rechner und Zeitpunkt.',
      h('button', { class: 'btn', onclick: () => importDialog(agents) }, icon('file'), 'Einzelne Datei'),
      h('button', { class: 'btn primary', onclick: () => sourceDialog(null, readers) }, icon('plus'), 'Quelle hinzufügen')),
    !data.sources.length ? card('Noch keine Acronis-Quelle',
      h('p', {}, 'Gib den Ordner frei, in dem Acronis die Archive ablegt (z. B. \\\\acronis01\\backups), und lege ihn hier als Quelle an. ',
        'Ein Windows-Rechner mit Acronis-Agent und Bastion-Agent durchsucht ihn mit allen Unterordnern; danach wählst du aus, was übernommen wird.'),
      h('button', { class: 'btn primary', onclick: () => sourceDialog(null, readers) }, icon('plus'), 'Quelle hinzufügen')) : null,
    data.sources.map((s) => sourceCard(s, data.imports, readers)));
}

function sourceCard(s, imports, readers) {
  const scanning = s.scan_status === 'queued' || s.scan_status === 'running';
  const cat = s.catalog;
  const head = h('div', { class: 'row-between' },
    h('div', { class: 'cell-main' }, h('div', { class: 'kpi-ic' }, icon('link')),
      h('div', {}, h('h3', {}, s.name), h('div', { class: 'small muted mono' }, s.path),
        h('div', { class: 'small muted' }, 'Liest: ', h('a', { href: '#/agents/' + s.agent_id }, s.agent_host || s.agent_id), ' ',
          s.agent_online ? badge('ok', 'online') : badge('bad', 'offline'), s.username ? ' · als ' + s.username : ''))),
    h('div', { class: 'actions' },
      h('button', { class: 'btn small', disabled: scanning, onclick: () => act(() => api('POST', `/api/acronis/${s.id}/scan`), 'Suche gestartet') }, icon('refresh'), 'Durchsuchen'),
      h('button', { class: 'btn small', onclick: () => sourceDialog(s, readers) }, 'Bearbeiten'),
      h('button', { class: 'btn small danger-o', onclick: () => confirmBox('Quelle entfernen', `„${s.name}“ wird aus Bastion entfernt. Bereits importierte Backups und die Acronis-Archive bleiben unangetastet.`, 'Entfernen', () => api('DELETE', '/api/acronis/' + s.id), true) }, icon('trash'))));
  let status = null;
  if (scanning) status = h('div', { class: 'callout' }, icon('refresh'), h('span', {}, 'Wird durchsucht … ', h('a', { href: '#/jobs/' + s.scan_job }, 'Auftrag ' + s.scan_job)));
  else if (s.scan_status === 'failed' || s.scan_status === 'canceled') status = h('div', { class: 'callout bad' }, icon('alert'), h('span', {}, 'Suche fehlgeschlagen: ' + (s.scan_message || s.scan_status) + ' ', h('a', { href: '#/jobs/' + s.scan_job }, 'Protokoll')));
  if (!cat) return h('section', { class: 'card' }, head, status || h('p', { class: 'muted' }, 'Noch nicht durchsucht.'));

  const byArchive = new Map();
  for (const i of imports) {
    const k = lower(i.archive);
    if (!byArchive.has(k)) byArchive.set(k, []);
    byArchive.get(k).push(i);
  }
  const archives = cat.archives || [];
  const filterIn = h('input', { type: 'search', placeholder: 'Filtern nach Name, Ordner, Laufwerk …', value: filters.get(s.id) || '' });
  const countEl = h('span', { class: 'muted small' });
  const importBtn = h('button', { class: 'btn primary' });
  const syncBtn = () => {
    const n = archives.filter((a) => picked.has(a.path)).length;
    importBtn.replaceChildren(icon('download'), n ? `${n} ausgewählte importieren` : 'Archive auswählen');
    importBtn.disabled = !n;
  };
  const rowStatus = (a, bid) => {
    const list = byArchive.get(lower(a.path)) || [];
    const same = [...list].reverse().find((i) => i.backup_id === bid);
    const done = list.filter((i) => i.status === 'success');
    const parts = [];
    if (same) {
      const txt = same.status === 'success' ? 'importiert' : same.status === 'failed' ? 'fehlgeschlagen' : same.status === 'running' ? 'wird importiert' : same.status === 'queued' ? 'wartet' : same.status;
      parts.push(h('a', { href: '#/jobs/' + same.job_id, title: same.message || '' }, badge(same.status, txt)));
    }
    const others = done.filter((i) => i !== same).length;
    if (others) parts.push(h('div', { class: 'small muted' }, `${others} anderer Zeitpunkt${others > 1 ? 'e' : ''} importiert`));
    const target = done.find((i) => i.target)?.target || list.find((i) => i.target)?.target;
    const host = done.find((i) => i.target_host)?.target_host;
    if (target) parts.push(h('div', { class: 'small' }, h('a', { href: '#/agents/' + target }, host || 'Maschine')));
    if (!parts.length && a.error) parts.push(h('span', { class: 'small', title: a.error }, badge('bad', 'nicht lesbar')));
    return parts.length ? h('div', {}, parts) : h('span', { class: 'muted small' }, 'neu');
  };
  const rows = archives.map((a) => {
    const backups = [...(a.backups || [])].sort((x, y) => y.time - x.time);
    const bid = chosen.get(a.path) || backups[0]?.id || '';
    const cb = h('input', { type: 'checkbox', checked: picked.has(a.path), disabled: !backups.length || !!a.error && !backups.length,
      onchange: () => { if (cb.checked) picked.set(a.path, sel.value); else picked.delete(a.path); syncBtn(); } });
    const statusCell = h('div', {}, rowStatus(a, bid));
    const sel = h('select', { disabled: !backups.length, onchange: () => {
      chosen.set(a.path, sel.value);
      if (picked.has(a.path)) picked.set(a.path, sel.value);
      statusCell.replaceChildren(rowStatus(a, sel.value));
    } }, backups.map((b, i) => h('option', { value: b.id, selected: b.id === bid },
      (b.time ? dt(b.time) : b.id) + ' · ' + (kindText[b.type] || b.type || '?') + (i === 0 ? ' (neuestes)' : ''))));
    return { a, cb, sel, statusCell, text: lower([a.name, a.folder, volumesText(a), a.error].join(' ')) };
  });
  const tbl = table([
    ['', (r) => r.cb, 'w-check'],
    ['Archiv', (r) => h('div', {}, h('b', {}, r.a.name), h('div', { class: 'small muted mono' }, r.a.folder || '(Hauptordner)'),
      r.a.error ? h('div', { class: 'small bad-text', title: r.a.error }, r.a.error.slice(0, 140)) : null)],
    ['Inhalt', (r) => h('span', { class: 'small' }, volumesText(r.a) || (r.a.kind && r.a.kind !== 'disk' ? 'kein Laufwerks-Backup (' + r.a.kind + ')' : '–'))],
    ['Zeitpunkt', (r) => r.a.backups?.length ? h('div', {}, r.sel, h('div', { class: 'small muted' }, `${r.a.backups.length} Backup${r.a.backups.length > 1 ? 's' : ''} im Archiv`)) : h('span', { class: 'muted' }, '–')],
    ['Größe', (r) => r.a.size ? bytes(r.a.size) : '–', 'num'],
    ['Status', (r) => r.statusCell],
  ], rows, { empty: 'Keine Acronis-Archive gefunden.', key: (r) => r.a.path });
  const applyFilter = () => {
    const q = lower(filterIn.value.trim());
    filters.set(s.id, filterIn.value);
    let shown = 0;
    tbl.querySelectorAll('tbody tr').forEach((tr, i) => { const ok = !q || rows[i].text.includes(q); tr.hidden = !ok; if (ok) shown++; });
    countEl.textContent = q ? `${num(shown)} von ${num(rows.length)} Archiven` : `${num(rows.length)} Archive`;
  };
  filterIn.oninput = applyFilter;
  const allBox = h('input', { type: 'checkbox', title: 'Alle angezeigten auswählen', onchange: () => {
    tbl.querySelectorAll('tbody tr').forEach((tr, i) => {
      const r = rows[i];
      if (tr.hidden || r.cb.disabled) return;
      r.cb.checked = allBox.checked;
      if (allBox.checked) picked.set(r.a.path, r.sel.value); else picked.delete(r.a.path);
    });
    syncBtn();
  } });
  tbl.querySelector('thead th')?.append(allBox);
  importBtn.onclick = () => {
    const list = rows.filter((r) => picked.has(r.a.path)).map((r) => ({ a: r.a, bid: picked.get(r.a.path) }));
    if (!list.length) return;
    confirmBox('Acronis-Backups importieren',
      `${list.length} Backup${list.length > 1 ? 's werden' : ' wird'} nacheinander von ${s.agent_host || 'dem lesenden Agent'} eingelesen und als Image-Backup gespeichert. ` +
      'Weitere Zeitpunkte desselben Archivs landen bei derselben Maschine.', 'Importieren', async () => {
        let ok = 0;
        const errs = [];
        for (const { a, bid } of list) {
          try { await api('POST', '/api/import', { source_id: s.id, archive: a.path, backup_id: bid, source: 'Acronis' }); ok++; picked.delete(a.path); } catch (e) { errs.push(a.name + ': ' + e.message); }
        }
        if (errs.length) toast(errs.join(' · '), true);
        if (ok) toast(`${ok} Import${ok > 1 ? 'e' : ''} gestartet – Fortschritt unter Aufträge`);
      });
  };
  syncBtn();
  applyFilter();
  return h('section', { class: 'card' }, head, status,
    h('div', { class: 'small muted' }, `Durchsucht ${ago(cat.scanned || s.scanned)} · ${num(cat.folders)} Ordner · ${num(archives.length)} Archive · `,
      `${num(archives.reduce((n, a) => n + (a.backups?.length || 0), 0))} Backups`),
    cat.errors?.length ? h('div', { class: 'callout bad' }, icon('alert'), h('span', {}, `${cat.errors.length} Ordner nicht lesbar: ` + cat.errors.slice(0, 3).join(' · '))) : null,
    h('div', { class: 'row-between' }, filterIn, countEl),
    tbl,
    h('div', { class: 'actions' }, importBtn));
}

function sourceDialog(s, readers) {
  if (!readers.length) { toast('Es wird ein Windows-Agent auf einem Rechner mit Acronis-Agent gebraucht.', true); return; }
  const name = h('input', { value: s?.name || '', placeholder: 'z. B. Acronis-NAS' });
  const path = h('input', { value: s?.path || '', class: 'mono', placeholder: '\\\\acronis01\\backups' });
  const reader = h('select', {}, readers.map((a) => h('option', { value: a.id, selected: a.id === s?.agent_id }, a.hostname + (a.online ? '' : ' (offline)'))));
  const user = h('input', { value: s?.username || '', placeholder: 'z. B. ACRONIS01\\backup (leer = Rechte des Agents)', autocomplete: 'off' });
  const pass = h('input', { type: 'password', autocomplete: 'new-password', placeholder: s?.has_password ? 'unverändert' : '' });
  const arcPass = h('input', { type: 'password', autocomplete: 'new-password', placeholder: s?.has_archive_password ? 'unverändert' : 'nur bei verschlüsselten Archiven' });
  modal(s ? 'Acronis-Quelle bearbeiten' : 'Acronis-Quelle hinzufügen', h('div', {},
    field('Name', name),
    field('Ordner', path, 'Freigabe oder lokaler Ordner, in dem Acronis die Archive ablegt. Alle Unterordner werden durchsucht.'),
    field('Lesender Windows-Agent', reader, 'Braucht den Acronis-Agent (Cyber Protect) mit Kommandozeilenwerkzeug und Zugriff auf den Ordner.'),
    h('div', { class: 'form-grid' }, field('Benutzer der Freigabe', user), field('Passwort', pass)),
    field('Archiv-Passwort', arcPass, 'Für verschlüsselte Archive; gilt für alle Archive der Quelle.'),
    h('div', { class: 'callout' }, icon('shield'), h('span', {}, 'Die Passwörter werden verschlüsselt gespeichert und nur dem lesenden Agent mit dem jeweiligen Auftrag übergeben.'))),
  h('button', { class: 'btn primary', onclick: async () => {
    const body = { name: name.value, path: path.value, agent_id: reader.value, username: user.value, password: pass.value, archive_password: arcPass.value };
    try {
      if (s) await api('PUT', '/api/acronis/' + s.id, body); else await api('POST', '/api/acronis', body);
      closeModal();
      toast(s ? 'Gespeichert' : 'Quelle angelegt – wird jetzt durchsucht');
      window.dispatchEvent(new Event('bastion-refresh'));
    } catch (e) { toast(e.message, true); }
  } }, s ? 'Speichern' : 'Anlegen und durchsuchen'), true);
}
