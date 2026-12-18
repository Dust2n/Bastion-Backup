// Dashboard dates use the calendar days of the server, including its cron jobs.
import { h, icon, card, badge, dt, ago, bytes, num, meter, fold, kpi, can, donut } from './lib.js';
import { backupState, healthKinds, machineLabel } from './fleet.js';

const dayLabel = (date, weekday = false) => new Date(date + 'T12:00:00').toLocaleDateString('de-DE', {
  weekday: weekday ? 'short' : undefined, day: '2-digit', month: '2-digit',
});
const sum = (arr, key) => arr.reduce((n, d) => n + d[key], 0);
const heading = (title, href, label) => h('div', { class: 'row-between' },
  h('h2', {}, title), h('a', { class: 'small', href }, label));

export function summaries(d, issues) {
  const ratio = d.repo?.bytes ? d.logical_bytes / d.repo.bytes : 0;
  const offline = d.agents - d.online;
  return h('div', { class: 'grid kpis dash-kpis' },
    h('a', { href: '#/agents' }, kpi('monitor', 'Erreichbare Agents', d.online + ' / ' + d.agents + ' online',
      offline + ' offline', !d.agents ? '' : d.online ? 'ok' : 'bad')),
    h('a', { href: '#/agents?health=issues' }, kpi(issues ? 'alert' : 'check', 'Backup-Status',
      issues ? num(issues) + (issues === 1 ? ' Hinweis' : ' Hinweise') : 'Keine Hinweise',
      '24 Std. · ' + num(d.ok24) + ' erfolgreich · ' + num(d.failed24) + ' fehlgeschlagen', issues ? 'warn' : 'ok')),
    h('a', { href: '#/storages' }, kpi('db', 'Gespeicherte Daten', bytes(d.repo?.bytes ?? d.logical_bytes),
      ratio ? bytes(d.logical_bytes) + ' logisch · Faktor ' + ratio.toFixed(1).replace('.', ',') : num(d.snapshots) + ' Backups')));
}

export function healthBadge(key) {
  const [, label, tone] = healthKinds.find(([k]) => k === key);
  return badge(tone, label);
}

export function healthPanel(stats, stale) {
  const parts = healthKinds.map(([cls, label]) => ({ cls, label, value: 0 }));
  const issues = [];
  for (const t of stats.health) {
    const key = backupState(t, stats.at, stale);
    const rank = parts.findIndex(p => p.cls === key);
    parts[rank].value++;
    if (rank) issues.push({ ...t, key, rank });
  }
  issues.sort((a, b) => b.rank - a.rank || a.last - b.last);
  const total = stats.health.length;
  const summary = card(heading('Backup-Status', '#/agents', 'Alle Maschinen'),
    total ? h('div', { class: 'health-summary' },
      h('div', { class: 'health-ring' }, donut(parts),
        h('div', {}, h('strong', {}, num(total)), h('span', { class: 'small muted' }, total === 1 ? 'Maschine' : 'Maschinen'))),
      h('div', { class: 'health-links' }, parts.map(p => h('a', { href: '#/agents?health=' + p.cls },
        h('i', { class: 'health-key ' + p.cls }), p.label, h('strong', {}, num(p.value)), icon('down')))))
      : h('p', { class: 'muted' }, 'Keine Maschinen erfasst.'),
  );
  summary.title = stale > 0 ? 'Veraltet nach ' + stale + (stale === 1 ? ' Tag' : ' Tagen') + ' ohne Backup' : 'Altersprüfung deaktiviert';
  const attention = card(heading('Backup-Hinweise (' + num(issues.length) + ')', '#/agents?health=issues', 'Alle anzeigen'),
    issues.length ? issues.slice(0, 5).map(x => h('a', {
      class: 'health-entry', href: '#/agents/' + x.agent_id + (x.vm_id ? '/vms/' + encodeURIComponent(x.vm_id) : ''),
    }, icon(x.vm_id ? 'vm' : 'server'),
    h('div', { title: x.agent_id + ' · ' + dt(x.last) }, h('strong', {}, machineLabel(x.name, x.vm_id || x.agent_id)),
      h('span', { class: 'small muted' }, x.vm_id ? ' · ' + machineLabel(x.host, x.agent_id) : '', x.last ? ' · ' + ago(x.last) : '')),
    healthBadge(x.key))) : h('p', { class: 'muted' }, total ? 'Alle Backups sind aktuell.' : 'Keine Maschinen erfasst.'));
  return { summary, attention, count: issues.length };
}

let showVolume = false;
export function backupActivity(days) {
  const body = h('div');
  const tabs = h('div', { class: 'tabs activity-tabs' });
  const draw = () => {
    const volume = showVolume;
    const value = d => volume ? d.new_bytes : d.ok + d.failed;
    const formatted = d => volume ? bytes(d.new_bytes) : d.ok + ' erfolgreich · ' + d.failed + ' fehlgeschlagen';
    const peak = Math.max(...days.map(value), 1);
    const top = volume ? bytes(sum(days, 'new_bytes')) + ' neu' : '';
    const label = h('div', { class: 'activity-summary' }, top);
    const chart = h('div', { class: 'activity-bars' }, days.map(d => {
      const text = dayLabel(d.day, true) + ' · ' + formatted(d);
      const bar = (n, tone) => n ? h('span', { class: tone, style: 'height:' + 100 * n / peak + '%' }) : null;
      const inspect = () => { label.textContent = text; };
      return h('button', { type: 'button', title: text, 'aria-label': text, onfocus: inspect, onmouseenter: inspect,
        onclick: inspect, onmouseleave: () => { label.textContent = top; }, onblur: () => { label.textContent = top; } },
        volume ? bar(d.new_bytes, 'volume') : [bar(d.failed, 'failed'), bar(d.ok, 'success')]);
    }));
    body.replaceChildren(h('div', { class: 'row-between chart-key' },
      volume ? '' : h('div', { class: 'legend' },
        h('span', {}, h('i', { class: 'dot-l ok' }), num(sum(days, 'ok')) + ' erfolgreich'),
        h('span', {}, h('i', { class: 'dot-l bad' }), num(sum(days, 'failed')) + ' fehlgeschlagen')), label),
      chart, h('div', { class: 'chart-days muted' }, days.map(d => h('span', {}, dayLabel(d.day)))));
    [...tabs.children].forEach((el, i) => { el.classList.toggle('active', !!i === volume); el.setAttribute('aria-pressed', String(!!i === volume)); });
  };
  ['Backups', 'Neue Daten'].forEach((name, i) => tabs.append(h('button', { onclick: () => { showVolume = !!i; draw(); } }, name)));
  draw();
  return card(h('div', { class: 'row-between' }, h('h2', {}, 'Backup-Verlauf · 14 Tage'), tabs), body);
}

// Discard readings before a resize. A full drive needs no trend estimate.
export function forecast(storage, readings, at) {
  const points = [];
  for (const x of readings) {
    if (x.total !== storage.total) points.length = 0;
    else if (x.at <= at) points.push(x);
  }
  const span = points.length ? (at - points[0].at) / 86400 : 0;
  const delta = points.length ? points[0].free - storage.free : 0;
  const ready = span >= 3 && points.length >= 4;
  const days = !storage.free ? 0 : ready && delta > 0 ? Math.ceil(storage.free * span / delta) : null;
  return { points, span, delta, ready, days };
}

export function capacityPanel(storages) {
  const rows = storages.map(s => {
    const used = s.total - s.free;
    const known = s.online && s.total > 0;
    return h('div', { class: 'capacity-item' },
      h('div', { class: 'row-between' }, h('a', { title: s.name, href: '#/storages?store=' + s.id }, s.name),
        known ? bytes(used) + ' / ' + bytes(s.total) : badge(s.online ? 'warn' : 'bad', s.online ? 'Unbekannt' : 'Offline')),
      known ? h('div', { class: 'row-between muted' }, meter(used, s.total), Math.round(100 * used / s.total) + ' %') : null);
  });
  return card(heading('Speicherorte', '#/storages', 'Verwalten'),
    h('div', { class: 'capacity-list' }, rows.length ? rows : 'Kein Speicherort eingerichtet'));
}

export function storagePanel(storages, d, stats) {
  const ratio = d.repo?.bytes ? d.logical_bytes / d.repo.bytes : 0;
  return card(heading('Speicherorte', '#/storages', 'Verwalten'),
    storages.length ? storages.map(s => {
      const name = h('a', { href: '#/storages?store=' + s.id }, s.name);
      if (!s.online || !s.total) return h('div', { class: 'store-mini row-between' }, name,
        s.online ? badge('warn', 'Kapazität unbekannt') : badge('bad', 'Offline'));
      const { points, delta, days, ready } = forecast(s, stats.history[s.id] || [], stats.at);
      const estimate = days === 0 ? 'Kein freier Speicher' : days !== null ?
        days > 3650 ? 'Reichweite über 10 Jahre' : 'Bei gleichem Wachstum voll in ca. ' + days + (days === 1 ? ' Tag' : ' Tagen') :
        ready ? 'Kein Nettowachstum im Messzeitraum' : 'Prognose nach mindestens 3 Tagen mit 4 Tagesmessungen.';
      return h('div', { class: 'store-mini' },
        h('div', { class: 'row-between' }, name, badge(s.free / s.total < 0.1 ? 'bad' : 'info', bytes(s.free) + ' frei')),
        meter(s.total - s.free, s.total, bytes(s.total - s.free) + ' von ' + bytes(s.total) + ' belegt'),
        h('div', { class: 'capacity-note' }, points.length > 1 ? h('div', {}, 'Veränderung seit ', dt(points[0].at), ' · ', delta < 0 ? '−' : '+', bytes(Math.abs(delta))) : null,
          h('strong', {}, estimate)),
        points.length > 1 ? fold('Laufwerksbelegung · ' + points.length + ' Messtage',
          h('div', { class: 'capacity-history' }, points.slice().reverse().map(x => h('div', { class: 'capacity-day small' },
            dt(x.at), h('div', { class: 'progress' }, h('div', { style: 'width:' + (100 * (1 - x.free / x.total)) + '%' })),
            h('span', {}, bytes(x.total - x.free) + ' belegt'))))) : null);
    }) : h('p', { class: 'muted' }, 'Noch kein Speicherort eingerichtet.'),
    fold('Speicherdetails', h('p', { class: 'small' }, d.snapshots + ' Backups · ' + bytes(d.logical_bytes) + ' Inhalt',
      ratio ? ' · ' + bytes(d.repo.bytes) + ' gespeichert · Deduplizierung ' + ratio.toFixed(1).replace('.', ',') + ' : 1' : ''),
      h('p', { class: 'small muted' }, 'Die Prognose nutzt die Änderung des freien Platzes auf dem gesamten Laufwerk über bis zu 30 Tage, einschließlich anderer Dateien und Bereinigungen.')));
}

export function calendarPanel(stats) {
  const planned = stats.calendar.some(day => day.plans.length);
  return card(heading('Geplante Backups', '#/plans', 'Backup-Pläne'),
    h('div', { class: 'small muted' }, 'Nächste 7 Tage · Serverzeit (' + stats.zone + ')'),
    planned ? h('div', { class: 'schedule-week' }, stats.calendar.map((day, i) => h('div', { class: 'schedule-day' + (i ? '' : ' today') },
      h('strong', {}, i ? dayLabel(day.date, true) : 'Heute'),
      day.plans.length ? day.plans.map(p => h(can('admin') ? 'a' : 'div', { class: 'schedule-event', href: can('admin') ? '#/plans/' + p.id : null },
        h('b', {}, p.first, p.count > 1 ? ' – ' + p.last : ''), h('div', {}, p.name),
        p.count > 1 ? h('small', {}, num(p.count) + ' Läufe') : null)) : h('span', { class: 'muted' }, '–'))))
      : h('div', { class: 'small muted' }, 'Keine Termine.'));
}
