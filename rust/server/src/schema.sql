-- Gleich mit internal/server/db.go: Beide Server lesen dieselbe Datenbank.
CREATE TABLE IF NOT EXISTS agents(
  id TEXT PRIMARY KEY, hostname TEXT, os TEXT, os_version TEXT DEFAULT '', arch TEXT, version TEXT,
  ips TEXT DEFAULT '[]', macs TEXT DEFAULT '[]', secret_hash TEXT, grp TEXT DEFAULT '', layout TEXT DEFAULT '',
  enrolled INTEGER, last_seen INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS tokens(
  hash TEXT PRIMARY KEY, label TEXT, grp TEXT DEFAULT '', plan_id INTEGER DEFAULT 0,
  created INTEGER, expires INTEGER, uses INTEGER);
CREATE TABLE IF NOT EXISTS plans(
  id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, kind TEXT, schedule TEXT, paths TEXT DEFAULT '[]',
  excludes TEXT DEFAULT '[]', keep_last INTEGER, keep_daily INTEGER, keep_weekly INTEGER, keep_monthly INTEGER,
  bandwidth_kbps INTEGER DEFAULT 0, use_snapshot INTEGER DEFAULT 1, enabled INTEGER DEFAULT 1, created INTEGER);
CREATE TABLE IF NOT EXISTS plan_targets(plan_id INTEGER, target TEXT, PRIMARY KEY(plan_id, target));
CREATE TABLE IF NOT EXISTS jobs(
  id INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT, plan_id INTEGER DEFAULT 0, type TEXT, params TEXT DEFAULT '{}',
  status TEXT, percent REAL DEFAULT 0, message TEXT DEFAULT '', log TEXT DEFAULT '', files INTEGER DEFAULT 0,
  bytes INTEGER DEFAULT 0, total INTEGER DEFAULT 0, snapshot_id TEXT DEFAULT '', created INTEGER,
  started INTEGER DEFAULT 0, finished INTEGER DEFAULT 0, cancel INTEGER DEFAULT 0, created_by TEXT DEFAULT '');
CREATE INDEX IF NOT EXISTS jobs_agent ON jobs(agent_id, status);
CREATE TABLE IF NOT EXISTS snapshots(
  id TEXT PRIMARY KEY, agent_id TEXT, plan_id INTEGER, time INTEGER, kind TEXT, files INTEGER, bytes INTEGER,
  new_bytes INTEGER, data TEXT, deleted INTEGER DEFAULT 0, keep INTEGER DEFAULT 0);
CREATE INDEX IF NOT EXISTS snapshots_agent ON snapshots(agent_id, time);
CREATE TABLE IF NOT EXISTS users(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE, pw TEXT, role TEXT, created INTEGER);
CREATE TABLE IF NOT EXISTS sessions(hash TEXT PRIMARY KEY, user_id INTEGER, expires INTEGER);
CREATE TABLE IF NOT EXISTS audit(id INTEGER PRIMARY KEY AUTOINCREMENT, time INTEGER, user TEXT, action TEXT, detail TEXT);
CREATE TABLE IF NOT EXISTS credentials(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, kind TEXT, username TEXT, secret BLOB, created INTEGER);
CREATE TABLE IF NOT EXISTS rollouts(
  id INTEGER PRIMARY KEY AUTOINCREMENT, target TEXT, method TEXT, cred_id INTEGER, plan_id INTEGER DEFAULT 0,
  grp TEXT DEFAULT '', status TEXT, message TEXT DEFAULT '', agent_id TEXT DEFAULT '', created INTEGER, updated INTEGER,
  token_hash TEXT DEFAULT '');
CREATE TABLE IF NOT EXISTS replacement_agents(
 agent_id TEXT PRIMARY KEY, job_id INTEGER UNIQUE NOT NULL, previous_hash TEXT NOT NULL, next_hash TEXT NOT NULL,
 seen INTEGER NOT NULL, expires INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS vm_guest(
  job_id INTEGER PRIMARY KEY, progress TEXT DEFAULT '{}', result TEXT DEFAULT 'null');
CREATE TABLE IF NOT EXISTS restore_tokens(
  hash TEXT PRIMARY KEY, code_hash TEXT DEFAULT '', job_id INTEGER, snapshot_id TEXT, agent_id TEXT, expires INTEGER);
CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS vms(
  agent_id TEXT, id TEXT, name TEXT, state TEXT DEFAULT '', data TEXT DEFAULT '{}', seen INTEGER DEFAULT 0,
  gone INTEGER DEFAULT 0, PRIMARY KEY(agent_id, id));
CREATE TABLE IF NOT EXISTS boot_rules(
 source TEXT, vm TEXT, target TEXT, storage TEXT, weekday INTEGER, clock TEXT, last_day TEXT DEFAULT '', PRIMARY KEY(source,vm));
CREATE TABLE IF NOT EXISTS volume_history(
  storage_id INTEGER, day TEXT, at INTEGER, free INTEGER, total INTEGER, PRIMARY KEY(storage_id,day));
CREATE TABLE IF NOT EXISTS storages(
  id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, kind TEXT, path TEXT, username TEXT DEFAULT '',
  secret BLOB, is_default INTEGER DEFAULT 0, created INTEGER);
CREATE TABLE IF NOT EXISTS restores(
  id INTEGER PRIMARY KEY AUTOINCREMENT, job_id INTEGER UNIQUE, time INTEGER, type TEXT, user TEXT DEFAULT '',
  snapshot_id TEXT DEFAULT '', source TEXT DEFAULT '', source_os TEXT DEFAULT '', snapshot_time INTEGER DEFAULT 0,
  target_host TEXT DEFAULT '', message TEXT DEFAULT '', report TEXT DEFAULT '{}', source_info TEXT DEFAULT '{}');
CREATE INDEX IF NOT EXISTS restores_time ON restores(time);
CREATE TABLE IF NOT EXISTS acronis_sources(
  id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT, agent_id TEXT, username TEXT DEFAULT '',
  secret BLOB, archive_secret BLOB, catalog TEXT DEFAULT '', scanned INTEGER DEFAULT 0, scan_job INTEGER DEFAULT 0, created INTEGER);
CREATE TABLE IF NOT EXISTS deletion_requests(
  id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, ref TEXT NOT NULL, title TEXT NOT NULL,
  user_id INTEGER NOT NULL, user TEXT NOT NULL, time INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'open',
  decided_by TEXT NOT NULL DEFAULT '', decided INTEGER NOT NULL DEFAULT 0);
CREATE UNIQUE INDEX IF NOT EXISTS deletion_requests_open ON deletion_requests(kind,ref) WHERE state='open';
CREATE TABLE IF NOT EXISTS pack_checks(
  storage_id INTEGER NOT NULL, pack TEXT NOT NULL, time INTEGER NOT NULL, PRIMARY KEY(storage_id,pack)) WITHOUT ROWID;
