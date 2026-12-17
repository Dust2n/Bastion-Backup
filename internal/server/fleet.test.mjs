// Run with node --test internal/server/fleet.test.mjs (Node 22.7+).
import test from 'node:test';
import assert from 'node:assert/strict';
import { platform, backupState, inventoryRows, selectMachines, pageRange } from './web/js/fleet.js';

const at = 1_800_000_000;
const filter = { q: '', sort: 'name', status: '', health: '' };
test('age limit is exclusive, can be disabled, and never masks a failed check', () => {
  const cutoff = at - 3 * 86400;
  assert.equal(backupState({ last: cutoff }, at, 3), 'current');
  assert.equal(backupState({ last: cutoff - 1 }, at, 3), 'stale');
  assert.equal(backupState({ last: cutoff - 1 }, at, 0), 'current');
  assert.equal(backupState({ last: 0 }, at, 0), 'missing');
  assert.equal(backupState({ last: 1, broken: true }, at, 3), 'broken');
});

test('host and guest health, archive filters and multi-word search', () => {
  const rows = inventoryRows({ at, stale_days: 3, agents: [
    { id: 'a', hostname: 'HV01', group: 'Köln', ips: ['10.0.1.7'], last_backup: at, online: true,
      vms: [{ id: '1', name: 'DB-1', state: 'Off' }, { id: '2', name: 'Old', gone: 1 }] },
    { id: 'b', hostname: '', removed: 1 },
    { id: 'c', hostname: 'Archiv', imported: true },
  ], health: [
    { agent_id: 'a', last: 0 }, { agent_id: 'a', vm_id: '1', last: at, broken: true },
    { agent_id: 'c', last: at },
  ] }, () => ['Nachts']);
  const select = extra => selectMachines(rows, { ...filter, ...extra });
  assert.equal(select({}).matches.length, 3);
  assert.equal(select({ health: 'missing' }).matches[0].last, 0);
  assert.equal(select({ health: 'issues' }).matches.length, 2);
  assert.equal(select({ q: 'HV01 nachts 10.0.1.7', type: 'vm', group: 'Köln' }).counts.broken, 1);
  assert.deepEqual(select({ status: 'offline' }).matches.map(r => r.name), ['DB-1']);
  assert.equal(select({ status: 'gone' }).matches[0].name, 'Old');
  assert.equal(select({ status: 'removed' }).matches[0].name, 'ID b');
  assert.equal(select({ q: 'nichts' }).matches.length, 0);
});

test('200 machines are sorted and filtered before pagination', () => {
  const rows = Array.from({ length: 200 }, (_, i) => ({
    name: 'PC-' + (200 - i), status: 'online', health: i % 2 ? 'current' : 'stale', search: '',
  }));
  const { matches, counts } = selectMachines(rows, filter);
  assert.equal(counts.issues, 100);
  assert.equal(matches[9].name, 'PC-10');
  const last = pageRange(matches.length, 8, 25);
  assert.equal(matches.slice(last.start, last.end).at(-1).name, 'PC-200');
  assert.deepEqual(pageRange(26, 8, 25), { page: 2, pages: 2, start: 25, end: 26 });
  assert.deepEqual(pageRange(0, -1, 25), { page: 1, pages: 1, start: 0, end: 0 });
});

test('platform labels use system metadata, not guesses from hostnames', () => {
  assert.deepEqual(platform({ os: 'windows', os_version: 'Windows Server 2022' }), ['windows', 'Windows Server']);
  assert.deepEqual(platform({ os: 'windows', hypervisor: true }), ['windows', 'Hyper-V']);
  assert.deepEqual(platform({ os: 'linux', os_version: 'Ubuntu 24.04 LTS' }), ['linux', 'Linux / Ubuntu']);
  assert.deepEqual(platform({ os: 'vmware' }), ['vm', 'VMware ESXi']);
  assert.deepEqual(platform({ type: 'database' }), ['db', 'Datenbank']);
  assert.deepEqual(platform({ hostname: 'SQL-01', os: 'windows' }), ['windows', 'Windows']);
});
