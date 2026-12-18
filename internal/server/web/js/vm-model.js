// All status decisions are derived from the server clock, stored snapshots and
// explicitly attributed jobs. Display names alone never identify a guest.
export const sources = { hyperv: 'Hyper-V', proxmox: 'Proxmox VE', vmware: 'VMware ESXi' };

export function vmSource(host, vm) {
  if (vm?.source) return Object.hasOwn(sources, vm.source) ? vm.source : '';
  if (host.proxy || host.os === 'vmware') return 'vmware';
  if (host.os === 'windows' && (host.hypervisor || vm)) return 'hyperv';
  if (host.os === 'linux' && (host.hypervisor || /proxmox/i.test(host.os_version))) return 'proxmox';
  return '';
}

export function platformGroups(agents) {
  const counts = new Map();
  for (const host of agents) {
    if (host.removed || host.imported) continue;
    const source = vmSource(host);
    if (source && !counts.has(source)) counts.set(source, 0);
    for (const vm of host.vms || []) {
      const key = vmSource(host, vm);
      if (key && !vm.gone) counts.set(key, (counts.get(key) || 0) + 1);
    }
  }
  return Object.entries(sources).filter(([id]) => counts.has(id)).map(([id, name]) => [id, name, counts.get(id)]);
}

export const vmKey = a => JSON.stringify([a.host.id, a.id]);
export const utcDay = at => Math.floor(at / 86400);
export const utcLabel = at => new Date(at * 1000).toLocaleString('de-DE', { timeZone: 'UTC', dateStyle: 'medium', timeStyle: 'short' });
export function daySeries(history, at) {
  const map = new Map((history || []).map(x => [utcDay(x.at), x]));
  return Array.from({ length: 14 }, (_, i) => map.get(utcDay(at) - 13 + i));
}
export function eventState(event) {
  if (!event) return 'unknown';
  return event.failed_job ? 'failed' : event.unusable ? 'broken' : 'success';
}
export function protection(row) {
  const last = row.a.history?.at(-1);
  if (row.health === 'broken') return 'broken';
  if (last?.failed_job && last.at >= (row.last || 0)) return 'failed';
  return row.health || 'unknown';
}

// The one-off endpoint takes VM names per host, not global VM IDs. Refuse
// ambiguous names rather than sending a request for the wrong guest.
export function backupGroups(guests) {
  const grouped = new Map();
  for (const a of guests) {
    const host = a.host;
    if (host.removed || host.imported || a.gone || !a.name?.trim()) throw Error('Die Auswahl enthält eine nicht verfügbare VM.');
    const candidates = host.vms.filter(v => !v.gone && v.name?.toLowerCase() === a.name.toLowerCase());
    if (candidates.length !== 1 || candidates[0].id !== a.id) throw Error(`${a.name} ist auf ${host.hostname} nicht eindeutig.`);
    if (!grouped.has(host.id)) grouped.set(host.id, { host, names: new Set() });
    grouped.get(host.id).names.add(a.name);
  }
  return [...grouped.values()].map(({ host, names }) => ({ host, names: [...names] }));
}

export function csvCell(value) {
  let text = String(value ?? '');
  if (/^[\s\u0000-\u001f]*[=+@-]/.test(text)) text = "'" + text;
  return '"' + text.replaceAll('"', '""') + '"';
}
