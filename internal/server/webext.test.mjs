// node --test internal/server/webext.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import { bytes, when, scheduleText, testKind, testHosts, networks, hypervisor, collectArchives, placeFor, parseTargets, newer, route, distinct, fitting, isShare } from './webext/logic.js';

test('sizes and times read like the rest of the web UI', () => {
  assert.equal(bytes(0), '0 B');
  assert.equal(bytes(12_884_901_888), '12,9 GB');
  assert.equal(bytes(107_374_182_400), '107 GB');
  const now = new Date(2026, 11, 22, 9, 0);
  assert.equal(when(0), '–');
  assert.equal(when(new Date(2026, 11, 22, 1, 10) / 1000, now), 'Heute, 01:10 Uhr');
  assert.equal(when(new Date(2026, 11, 19, 8, 49) / 1000, now), '19.12.2026, 08:49 Uhr');
});

test('schedules and kinds of tests', () => {
  assert.equal(scheduleText(null), 'Kein Zeitplan');
  assert.equal(scheduleText({ day: -1, clock: '05:30' }), 'Täglich, 05:30 Uhr');
  assert.equal(scheduleText({ day: 0, clock: '05:30' }), 'Sonntag, 05:30 Uhr');
  assert.equal(testKind('@check-vm'), 'VM-Backups des Hosts prüfen');
  assert.equal(testKind('661ce944'), 'VM starten');
});

test('only online hosts that can start the backup are offered', () => {
  const targets = [
    { agent_id: 'a', online: true, target: { boot_test: true, image_boot_test: false, kind: 'hyperv', switches: ['SET'] } },
    { agent_id: 'b', online: true, target: { boot_test: true, image_boot_test: true, kind: 'proxmox', bridges: ['vmbr1'] } },
    { agent_id: 'c', online: false, target: { boot_test: true, image_boot_test: true } },
    { agent_id: 'd', online: true, target: {} },
  ];
  assert.deepEqual(testHosts(targets, 'vm-id').map((t) => t.agent_id), ['a', 'b']);
  assert.deepEqual(testHosts(targets, '@image').map((t) => t.agent_id), ['b']);
  assert.deepEqual(networks(targets[0].target), ['SET']);
  assert.deepEqual(networks(targets[1].target), ['vmbr1']);
  assert.deepEqual(networks(undefined), []);
  assert.deepEqual(['proxmox', 'vmware', 'hyperv'].map(hypervisor), ['Proxmox', 'ESXi', 'Hyper-V']);
});

test('an archive in two places is one entry, read from the online agent', () => {
  const archive = (path, backups) => ({ name: 'PC-01', folder: 'Büro', path, backups: backups.map((id) => ({ id, time: Number(id) })) });
  const sources = [
    { id: 1, agent_online: false, catalog: { archives: [archive('D:\\PC-01.tibx', ['1', '2', '3'])] } },
    { id: 2, agent_online: true, catalog: { archives: [archive('\\\\nas\\PC-01.tibx', ['1', '2'])] } },
    { id: 3, agent_online: true },
  ];
  const [e, ...rest] = collectArchives(sources, [
    { job_id: 5, archive: '\\\\NAS\\pc-01.tibx', status: 'success', target: 'x', target_host: 'PC-01-NEU', backup_id: '1' },
    { job_id: 9, archive: 'D:\\PC-01.tibx', status: 'failed', backup_id: '2' },
  ]);
  assert.equal(rest.length, 0);
  assert.deepEqual(e.backups.map((b) => b.id), ['3', '2', '1']);
  assert.equal(e.places[0].source.id, 2);
  assert.equal(e.targetHost, 'PC-01-NEU');
  assert.equal(e.failed.job_id, 9);
  assert.equal(placeFor(e, 0, '2').source.id, 2);
  assert.equal(placeFor(e, 0, '3').source.id, 1); // nur dort vorhanden
});

test('targets are trimmed and unique, the hash gives page and tab', () => {
  assert.deepEqual(parseTargets(new Set(['PC-01']), 'PC-01\n  10.0.0.5 \n\nPC-02, PC-03'), ['PC-01', '10.0.0.5', 'PC-02', 'PC-03']);
  assert.deepEqual(route('#Verwaltung/Updates%20und%20Wartung'), { page: 'Verwaltung', tab: 'Updates und Wartung' });
  assert.deepEqual(route('#Backups?suche=a%2Fb&status=bad'), { page: 'Backups', tab: '' });
  assert.deepEqual(route('#%E0%A4%A'), { page: '', tab: '' });
});

test('rescue media are outdated only when their agent is older', () => {
  const order = ['0.7.0', '0.7.0+dev202612200900.gabc', '0.7.1', '0.8.0+rc1', '0.8.0+rc2', '0.8.0+rc10', '0.8.0', '0.10.0'];
  order.forEach((a, i) => order.forEach((b, j) => assert.equal(newer(a, b), i > j, `${a} > ${b}`)));
});

test('systems of the same name are told apart by address or last contact', () => {
  const all = [
    { id: '1', hostname: 'pc', ips: ['10.0.0.1'], last_seen: 1 }, { id: '2', hostname: 'pc', ips: ['10.0.0.2'] },
    { id: '3', hostname: 'srv', ips: ['10.0.0.3'], last_seen: 1 }, { id: '4', hostname: 'srv', ips: ['10.0.0.3'], last_seen: 90000 }, { id: '5', hostname: 'nas', ips: null },
  ];
  assert.equal(distinct(all[0], all), 'pc · 10.0.0.1');
  assert.equal(distinct(all[4], all), 'nas');
  assert.match(distinct(all[2], all), /^srv · 10\.0\.0\.3 · zuletzt /);
});

test('the explorer shows folders and matching files, shares need a name', () => {
  const all = [{ name: 'alt.tibx', dir: true }, { name: 'PC-01.TIBX' }, { name: 'PC-01.tib' }, { name: 'tibx' }, { name: 'PC-01.tibx.txt' }];
  assert.deepEqual(fitting(all, ['tibx', 'tib']).map((e) => e.name), ['alt.tibx', 'PC-01.TIBX', 'PC-01.tib']);
  assert.ok(isShare('\\\\nas\\acronis') && isShare('\\\\nas\\acronis\\Büro'));
  assert.ok(!isShare('\\\\nas') && !isShare('\\\\nas\\') && !isShare('D:\\Acronis') && !isShare(''));
});
