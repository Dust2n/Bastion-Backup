// Dashboard dates use the calendar days of the server, including its cron jobs.
import { h, icon, card, badge, dt, ago, bytes, num, meter, fold, kpi, can } from './lib.js';

const dayLabel = (date, weekday = false) => new Date(date + 'T12:00:00').toLocaleDateString('de-DE', {
  weekday: weekday ? 'short' : undefined, day: '2-digit', month: '2-digit',
});
const sum = (arr, key) => arr.reduce((n, d) => n + d[key], 0);
const heading = (title, href, label) => h('div', { class: 'row-between' },
  h('h2', {}, title), h('a', { class: 'small', href }, label));

export function summaries(d, stats) {
  const ok = sum(stats.days, 'ok'), failed = sum(stats.days, 'failed'), total = ok + failed;
  const rate = total ? (100 * ok / total).toLocaleString('de-DE', { maximumFractionDigits: 1 }) + ' %' : '–';
  return h('div', { class: 'grid kpis dash-kpis' },
    h('a', { href: '#/agents' }, kpi('monitor', 'Agents online', d.online + ' / ' + d.agents,
      d.agents ? d.agents === d.online ? 'Alle erreichbar' : (d.agents - d.online) + ' offline' : 'Noch keine Agents')),
    h('a', { href: '#/jobs?status=all&type=backup' }, kpi('shield', 'Erfolgsquote', rate,
      total ? num(ok) + ' von ' + num(total) + ' · 30 Tage' : 'Keine Versuche in 30 Tagen', total && !failed ? 'ok' : '')),
    h('a', { href: '#/jobs?status=success&type=backup' }, kpi('check', 'Erfolgreich', num(d.ok24), 'Backups · 24 Stunden', 'ok')),
    h('a', { href: '#/jobs?status=failed&type=backup' }, kpi('alert', 'Fehlgeschlagen', num(d.failed24), 'Backups · 24 Stunden', d.failed24 ? 'bad' : '')));
}

let problemsOnly = false;
export function healthPanel(stats, stale) {
  const targets = stats.health.map(x => {
    const old = stale > 0 && x.last < stats.at - stale * 86400;
    const rank = x.broken ? 0 : !x.last ? 1 : old ? 2 : 3;
    return { ...x, rank };
  }).sort((a, b) => a.rank - b.rank || a.last - b.last);
  const problems = targets.filter(x => x.rank !== 3);
  const list = h('div', { class: 'health-list' });
  const button = h('button', { type: 'button', class: 'btn small', onclick: () => { problemsOnly = !problemsOnly; draw(); } });
  const draw = () => {
    const filtered = problemsOnly && problems.length > 0;
    button.textContent = filtered ? 'Alle anzeigen' : 'Nur Hinweise (' + problems.length + ')';
    button.setAttribute('aria-pressed', String(filtered));
    list.replaceChildren(...(filtered ? problems : targets).map(x => h('a', {
      class: 'health-entry', href: '#/agents/' + x.agent_id + (x.vm_id ? '/vms/' + encodeURIComponent(x.vm_id) : ''),
    }, icon(x.vm_id ? 'vm' : 'server'),
    h('div', {}, h('strong', {}, x.name), h('div', { class: 'small muted', title: dt(x.last) },
      x.host ? x.host + ' · ' : '', x.last ? ago(x.last) : 'Kein Backup vorhanden')),
    badge(['bad', 'warn', 'warn', 'ok'][x.rank], ['Prüffehler', 'Fehlt', 'Veraltet', 'Aktuell'][x.rank]))));
  };
  draw();
  return card(h('div', { class: 'row-between' }, h('h2', {}, 'Backup-Status'), problems.length ? button : null),
    targets.length ? h('div', { class: 'small muted' }, (targets.length - problems.length) + ' von ' + targets.length + ' aktuell · ',
      stale > 0 ? 'Warnung nach ' + stale + (stale === 1 ? ' Tag' : ' Tagen') : 'Altersprüfung aus') : h('p', { class: 'muted' }, 'Keine Maschinen erfasst.'),
    list);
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
    const top = volume ? bytes(sum(days, 'new_bytes')) + ' neu gespeichert' : num(sum(days, 'ok') + sum(days, 'failed')) + ' abgeschlossene Versuche';
    const label = h('div', { class: 'activity-summary' }, top);
    const chart = h('div', { class: 'activity-bars' }, days.map(d => {
      const text = dayLabel(d.day, true) + ' · ' + formatted(d);
      const bar = (n, tone) => n ? h('span', { class: tone, style: 'height:' + 100 * n / peak + '%' }) : null;
      const inspect = () => { label.textContent = text; };
      return h('button', { type: 'button', title: text, 'aria-label': text, onfocus: inspect, onmouseenter: inspect,
        onclick: inspect, onmouseleave: () => { label.textContent = top; }, onblur: () => { label.textContent = top; } },
        volume ? bar(d.new_bytes, 'volume') : [bar(d.failed, 'failed'), bar(d.ok, 'success')]);
    }));
    body.replaceChildren(label, chart, h('div', { class: 'row-between small muted' },
      [0, 7, 14, 21, 29].map(i => h('span', {}, dayLabel(days[i].day)))),
      volume ? h('p', { class: 'small muted' }, 'Neue Daten laut Backup-Metadaten. Bereinigungen und andere Dateien sind hier nicht eingerechnet.') :
        h('div', { class: 'legend' }, h('span', {}, h('i', { class: 'dot-l ok' }), num(sum(days, 'ok')) + ' erfolgreich'),
          h('span', {}, h('i', { class: 'dot-l bad' }), num(sum(days, 'failed')) + ' fehlgeschlagen')));
    [...tabs.children].forEach((el, i) => { el.classList.toggle('active', !!i === volume); el.setAttribute('aria-pressed', String(!!i === volume)); });
  };
  ['Backups', 'Neue Daten'].forEach((name, i) => tabs.append(h('button', { onclick: () => { showVolume = !!i; draw(); } }, name)));
  draw();
  return card('Letzte 30 Tage', tabs, body);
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

export function storagePanel(storages, d, stats) {
  const ratio = d.repo?.bytes ? d.logical_bytes / d.repo.bytes : 0;
  return card(heading('Speicherorte', '#/storages', 'Verwalten'),
    storages.length ? storages.map(s => {
      const name = h('strong', {}, s.name);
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
    h('div', { class: 'schedule-week' }, stats.calendar.map((day, i) => h('div', { class: 'schedule-day' + (i ? '' : ' today') },
      h('strong', {}, i ? dayLabel(day.date, true) : 'Heute'),
      day.plans.length ? day.plans.map(p => h(can('admin') ? 'a' : 'div', { class: 'schedule-event', href: can('admin') ? '#/plans/' + p.id : null },
        h('b', {}, p.first, p.count > 1 ? ' – ' + p.last : ''), h('div', {}, p.name),
        p.count > 1 ? h('small', {}, num(p.count) + ' Läufe') : null)) : h('span', { class: 'muted' }, '–')))),
    planned ? null : h('div', { class: 'small muted' }, 'Keine automatischen Backups in diesem Zeitraum. Manuelle Pläne haben keinen festen Termin.'));
}
