// Dashboard and inventory use the same server time, threshold and snapshot checks.
export const healthKinds = [
  ['current', 'Aktuell', 'ok'],
  ['stale', 'Veraltet', 'warn'],
  ['missing', 'Ohne Backup', 'warn'],
  ['broken', 'Prüffehler', 'bad'],
];

export function backupState(target, at, staleDays) {
  if (target.broken) return 'broken';
  if (!target.last) return 'missing';
  return staleDays > 0 && target.last < at - staleDays * 86400 ? 'stale' : 'current';
}

export const machineLabel = (name, id) => name?.trim() || 'ID ' + id;
export const machineKinds = { server: 'Server', pc: 'PC', vm: 'VM' };
export function machineType(a) {
  if (a.vm) return 'vm';
  if (a.machine_type) return a.machine_type;
  if (a.hypervisor || a.vms?.length || /server/i.test(a.os_version)) return 'server';
  return a.os === 'linux' && !/desktop|workstation/i.test(a.os_version) ? 'server' : 'pc';
}

export function platform(a) {
  if (a.vm) return ['vm', 'VM'];
  if (a.os === 'vmware' || a.proxy) return ['vm', 'VMware ESXi'];
  if (a.os === 'windows') {
    if (a.hypervisor || a.vms?.length) return ['windows', 'Hyper-V'];
    return ['windows', /server/i.test(a.os_version) ? 'Windows Server' : 'Windows'];
  }
  if (a.os === 'linux') {
    const distro = (a.os_version || '').match(/Ubuntu|Debian|Fedora|CentOS|Rocky|AlmaLinux|SUSE|Proxmox/i);
    return ['linux', distro ? 'Linux / ' + distro[0] : 'Linux'];
  }
  if (['db', 'database', 'sql'].includes(a.type) || a.os === 'database') return ['db', 'Datenbank'];
  if (a.type && !a.agent_id) return ['server', 'Bastion'];
  const type = machineType(a);
  return [type === 'pc' ? 'monitor' : type, a.os || (a.type ? '–' : machineKinds[type])];
}

function machineStatus(host, a) {
  if (host.removed) return 'removed';
  if (a.gone) return 'gone';
  if (a.imported) return 'imported';
  if (!a.vm) return a.online ? 'online' : 'offline';
  if (a.state === 'Running') return 'online';
  return a.state === 'Off' ? 'offline' : 'other';
}

const collator = new Intl.Collator('de', { numeric: true, sensitivity: 'base' });
const targetKey = (id, vm = '') => id + '/' + vm;

export function inventoryRows(data, guestPlans) {
  const targets = new Map(data.health.map(t => [targetKey(t.agent_id, t.vm_id), t]));
  const rows = [];
  for (const host of data.agents) {
    for (const a of [host, ...(host.vms || []).map(v => ({ ...v, vm: true, host }))]) {
      const t = targets.get(targetKey(host.id, a.vm ? a.id : ''));
      const name = machineLabel(a.vm ? a.name : a.hostname, a.id);
      const address = a.vm ? machineLabel(host.hostname, host.id) :
        host.ips?.[0] || (host.hostname?.trim() ? 'ID ' + host.id.slice(0, 8) : '');
      const plans = a.vm ? guestPlans(a, host) : a.plans || [];
      const status = machineStatus(host, a);
      const system = platform(a)[1];
      const search = [name, system, a.id, host.hostname, host.id, ...(host.ips || []), host.group, ...plans].join(' ').toLowerCase();
      rows.push({ a, name, system, address, status, search, type: machineType(a), group: host.group, plan: plans.join(', '),
        last: t?.last ?? a.last_backup, health: t ? backupState(t, data.at, data.stale_days) : '' });
    }
  }
  return rows;
}

export function selectMachines(rows, f) {
  const words = f.q.toLowerCase().trim().split(/\s+/);
  const scope = rows.filter(r => {
    if (f.group && f.group !== r.group || f.type && f.type !== r.type) return false;
    if ((r.status === 'removed') !== (f.status === 'removed')) return false;
    if ((r.status === 'gone') !== (f.status === 'gone')) return false;
    switch (f.status) {
      case 'unplanned': if (r.plan) return false; break;
      case 'update': if (!r.a.update_available) return false; break;
      case 'failed': if (r.a.last_status !== 'failed') return false; break;
      default: if (f.status && f.status !== r.status) return false;
    }
    return words.every(w => r.search.includes(w));
  });
  const counts = { '': scope.length };
  for (const r of scope) if (r.health) counts[r.health] = (counts[r.health] || 0) + 1;
  counts.issues = (counts.broken || 0) + (counts.stale || 0) + (counts.missing || 0);
  const matches = scope.filter(r => f.health === 'issues' ? r.health && r.health !== 'current' : !f.health || r.health === f.health);
  matches.sort((a, b) => {
    let order;
    if (f.sort === 'last') order = a.last - b.last;
    else order = collator.compare(a[f.sort], b[f.sort]);
    return (f.desc ? -order : order) || collator.compare(a.name, b.name);
  });
  return { matches, counts };
}

export function pageRange(count, page, size) {
  const pages = Math.max(1, Math.ceil(count / size));
  page = Math.min(pages, Math.max(1, Math.trunc(page) || 1));
  const start = (page - 1) * size;
  return { page, pages, start, end: Math.min(start + size, count) };
}
