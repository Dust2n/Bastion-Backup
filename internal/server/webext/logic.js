// Reine Funktionen ohne DOM, geprüft in webext.test.mjs.

const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
export function bytes(n) {
  let i = 0;
  n = Number(n) || 0;
  while (n >= 1000 && i < units.length - 1) { n /= 1000; i++; }
  return n.toLocaleString('de-DE', { maximumFractionDigits: n >= 100 || i === 0 ? 0 : 1 }) + ' ' + units[i];
}

export function when(ts, now = new Date()) {
  if (!ts) return '–';
  const d = new Date(ts * 1000);
  const clock = d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' }) + ' Uhr';
  const day = d.toDateString() === now.toDateString() ? 'Heute'
    : d.toLocaleDateString('de-DE', { day: '2-digit', month: '2-digit', year: 'numeric' });
  return day + ', ' + clock;
}

// Was der Explorer aus einem Ordner zeigt: alle Ordner, sonst nur passende Dateien.
export const fitting = (entries, endings) => entries.filter((e) => e.dir || endings.some((x) => e.name.toLowerCase().endsWith('.' + x)));
// \\server\freigabe, auch mit Ordnern darin
export const isShare = (path) => /^\\\\[^\\]+\\[^\\]+/.test(path);

export const days = ['Sonntag', 'Montag', 'Dienstag', 'Mittwoch', 'Donnerstag', 'Freitag', 'Samstag'];
export const scheduleText = (rule) => rule ? (rule.day === -1 ? 'Täglich' : days[rule.day]) + ', ' + rule.clock + ' Uhr' : 'Kein Zeitplan';

const scopes = {
  '@image': 'Systemabbild starten',
  '@check-image': 'Systemabbild prüfen',
  '@check-files': 'Datei-Backup prüfen',
  '@check-vm': 'VM-Backups des Hosts prüfen',
};
export const testKind = (vm) => scopes[vm] || 'VM starten';
export const isCheck = (vm) => vm.startsWith('@check-');

// Testhosts, die eine VM (oder ein Systemabbild) starten können.
export const testHosts = (targets, vm) => targets.filter((t) => t.online && t.target.boot_test && (vm !== '@image' || t.target.image_boot_test));
export const hypervisor = (kind) => ({ proxmox: 'Proxmox', vmware: 'ESXi' })[kind] || 'Hyper-V';
export const networks = (target) => (target?.kind === 'proxmox' ? target.bridges : target?.switches) || [];

const lower = (s) => (s || '').toLowerCase();
export function volumesText(archive) {
  return (archive.volumes || []).map((v) => (v.letter ? v.letter + ': ' : v.label ? v.label + ' ' : '') + bytes(v.size)).join(' · ');
}

// Dasselbe Archiv liegt oft an mehreren Orten (Platte und NAS): ein Eintrag je
// Archiv, gelesen vom ersten Speicherort, dessen Agent online ist.
export function collectArchives(sources, imports) {
  const byPath = new Map();
  for (const i of imports) byPath.set(lower(i.archive), [...(byPath.get(lower(i.archive)) || []), i]);
  const entries = new Map();
  for (const source of sources) {
    for (const archive of source.catalog?.archives || []) {
      const key = lower((archive.folder || '') + '\\' + archive.name);
      const e = entries.get(key) || { key, name: archive.name, archive, places: [], imports: [] };
      entries.set(key, e);
      e.places.push({ source, archive });
      e.imports.push(...(byPath.get(lower(archive.path)) || []));
      if ((archive.backups?.length || 0) > (e.archive.backups?.length || 0)) e.archive = archive;
    }
  }
  for (const e of entries.values()) {
    e.places.sort((x, y) => Number(y.source.agent_online) - Number(x.source.agent_online));
    e.imports.sort((x, y) => x.job_id - y.job_id);
    e.backups = [...(e.archive.backups || [])].sort((x, y) => y.time - x.time);
    e.done = e.imports.filter((i) => i.status === 'success');
    e.active = e.imports.filter((i) => i.status === 'queued' || i.status === 'running');
    const last = e.imports.at(-1);
    e.failed = last?.status === 'failed' ? last : null;
    const owner = e.done.at(-1) || e.imports.find((i) => i.target_host);
    e.target = owner?.target || '';
    e.targetHost = owner?.target_host || '';
    e.text = lower([e.name, e.archive.folder, volumesText(e.archive), e.targetHost].join(' '));
  }
  return [...entries.values()].sort((x, y) => x.name.localeCompare(y.name, 'de'));
}

// Speicherort, aus dem ein Zeitpunkt gelesen wird: der gewählte, sonst der
// erste, in dessen Archiv der Zeitpunkt steht.
export function placeFor(entry, index, backup) {
  const has = (p) => p.archive.backups?.some((b) => b.id === backup);
  const chosen = entry.places[index] || entry.places[0];
  return has(chosen) ? chosen : entry.places.find(has) || chosen;
}

export function parseTargets(selected, text) {
  return [...new Set([...selected, ...text.split(/[\n,;]+/).map((x) => x.trim()).filter(Boolean)])];
}

// Ob Version a neuer ist als b. Vorabversionen (+rc) kommen vor der fertigen
// Version, Zwischenstände (+dev) danach.
export function newer(a, b) {
  const parts = (v) => { const [n, x = ''] = v.split('+'); return [n, x.startsWith('rc') ? 0 : x ? 2 : 1, x]; };
  const [x, y] = [parts(a), parts(b)];
  const by = (i) => String(x[i]).localeCompare(String(y[i]), 'en', { numeric: true });
  return (by(0) || by(1) || by(2)) > 0;
}

// Hash der Oberfläche: #Seite/Reiter?Filter
export function route(hash) {
  let t = '';
  try { t = decodeURIComponent(hash.slice(1).split('?')[0]); } catch { /* ungültiger Hash */ }
  const [page, tab = ''] = t.split('/');
  return { page, tab };
}

// Name in Auswahllisten. Heißen mehrere Systeme gleich, steht die Adresse
// dabei, bei gleicher Adresse der letzte Kontakt (wie distinct() in model.ts)
export function distinct(a, all) {
  const twins = all.filter((x) => x.hostname === a.hostname && x.id !== a.id);
  if (!twins.length) return a.hostname;
  const own = a.ips?.[0];
  const parts = [a.hostname, own];
  if ((!own || twins.some((x) => x.ips?.[0] === own)) && a.last_seen) parts.push('zuletzt ' + when(a.last_seen));
  return parts.filter(Boolean).join(' · ');
}
