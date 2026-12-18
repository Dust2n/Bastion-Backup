// Run with node --test internal/server/*.test.mjs (Node 22.7+).
import test from 'node:test';
import assert from 'node:assert/strict';
import { vmKey, vmSource, platformGroups, daySeries, protection, eventState, backupGroups, csvCell } from './web/js/vm-model.js';
import { readSchedule, writeSchedule, describeSchedule } from './web/js/plan-schedule.js';

test('shortcuts reflect attached sources, independent of OS-only machines and removed hosts', () => {
  const linux = { os: 'linux', vms: [{ source: 'proxmox' }, { source: 'proxmox', gone: 1 }] };
  const proxy = { proxy: 'a', vms: [{}] };
  assert.deepEqual(platformGroups([{ os: 'windows' }, { os: 'linux' }, { ...proxy, removed: 1 }]), []);
  assert.deepEqual(platformGroups([{ os: 'windows', hypervisor: true }, linux, proxy]), [
    ['hyperv', 'Hyper-V', 0], ['proxmox', 'Proxmox VE', 1], ['vmware', 'VMware ESXi', 1],
  ]);
  assert.equal(vmSource(linux, { source: 'other' }), '');
  assert.equal(vmSource({ os: 'windows' }, {}), 'hyperv');
});

test('one-off requests never mix hosts, duplicate guests or guess ambiguous names', () => {
  const one = { id: 'a', name: 'SQL' };
  const two = { id: 'b', name: 'Web' };
  const host = { id: 'hv1', hostname: 'hv1', vms: [one, two] };
  const other = { ...host, id: 'hv2' };
  const a = { ...one, host }, b = { ...one, host: other };
  assert.notEqual(vmKey(a), vmKey(b));
  assert.deepEqual(backupGroups([a, b, a, { ...two, host }]), [
    { host, names: ['SQL', 'Web'] }, { host: other, names: ['SQL'] },
  ]);
  assert.throws(() => backupGroups([{ ...a, gone: 1 }]));
  assert.throws(() => backupGroups([{ ...a, host: { ...host, imported: true } }]));
  assert.throws(() => backupGroups([{ ...a, id: 'wrong' }]));
  host.vms.push({ id: 'c', name: 'sql' });
  assert.throws(() => backupGroups([a]), /nicht eindeutig/);
});

test('14 UTC dates handle year boundaries, retention gaps and success after failure', () => {
  const at = Date.UTC(2026, 0, 1) / 1000;
  const history = [{ at: at - 86400 * 14 }, { at: at - 1, failed_job: 3 }, { at, snapshot: 's', failures: 1 }];
  const days = daySeries(history, at);
  assert.equal(days.length, 14);
  assert.equal(eventState(days[0]), 'unknown');
  assert.equal(eventState(days[12]), 'failed');
  assert.equal(eventState(days[13]), 'success');
  assert.equal(eventState({ unusable: true }), 'broken');
  const row = { a: { history }, health: 'current', last: at };
  assert.equal(protection(row), 'current');
  history.push({ at: at + 1, failed_job: 4 });
  assert.equal(protection(row), 'failed');
  assert.equal(protection({ ...row, health: 'broken' }), 'broken');
});

test('CSV quotes fields and neutralizes spreadsheet formulas after whitespace', () => {
  assert.equal(csvCell('a;"b"'), '"a;""b"""');
  for (const prefix of ['=', '-', '+', '@', '\t=']) assert.ok(csvCell(prefix + 'cmd').startsWith('"\''));
});

test('common schedules round-trip, unfamiliar cron expressions remain untouched', () => {
  for (const cron of ['', '0 22 * * *', '30 12 * * 1-5', '0 2 * * 0', '5 0 * * 3', '0 3 1 * *',
    '0 */4 * * *', '0 * * * *', '0 8 1 * 1', '*/10 8-18 * * 1-5', '@daily']) {
    const { type, time, day } = readSchedule(cron);
    assert.equal(writeSchedule(type, time, day, cron), cron);
  }
  assert.equal(describeSchedule('0 2 * * *'), 'Täglich · 02:00');
  assert.equal(describeSchedule('0 8 1 * 1'), null);
  assert.equal(writeSchedule('weekly', '07:05', '6'), '5 7 * * 6');
});
