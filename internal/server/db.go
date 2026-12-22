package server

import (
	"database/sql"
	"encoding/json"
	"fmt"
	"strconv"
	"time"

	_ "modernc.org/sqlite"
)

const schema = `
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
`

// migrations add columns to databases created by older versions.
var migrations = []struct{ table, column, def string }{
	{"boot_rules", "recovery_switch", "TEXT NOT NULL DEFAULT ''"},
	{"plans", "storage_id", "INTEGER DEFAULT 0"},
	{"agents", "hardware", "TEXT DEFAULT ''"},
	{"restores", "source_info", "TEXT DEFAULT '{}'"},
	{"agents", "machine_id", "TEXT DEFAULT ''"},
	{"agents", "clone_of", "TEXT DEFAULT ''"},
	{"agents", "clone_seen", "INTEGER DEFAULT 0"},
	{"agents", "clone_info", "TEXT DEFAULT ''"},
	{"agents", "restore_job", "INTEGER DEFAULT 0"},
	// placeholder for a machine whose backups were imported (no agent)
	{"agents", "imported", "INTEGER DEFAULT 0"},
	{"snapshots", "storage_id", "INTEGER DEFAULT 0"},
	{"rollouts", "attempts", "INTEGER DEFAULT 0"},
	{"rollouts", "next_try", "INTEGER DEFAULT 0"},
	{"agents", "removed", "INTEGER DEFAULT 0"},
	{"snapshots", "verified", "INTEGER DEFAULT 0"},
	{"snapshots", "verify_ok", "INTEGER DEFAULT 0"},
	{"snapshots", "verify_msg", "TEXT DEFAULT ''"},
	{"snapshots", "job_id", "INTEGER DEFAULT 0"},
	{"snapshots", "damaged", "INTEGER DEFAULT 0"},
	{"agents", "replaces", "TEXT DEFAULT ''"},
	{"jobs", "retry_of", "INTEGER DEFAULT 0"},
	{"jobs", "retry_attempt", "INTEGER DEFAULT 0"},
	{"jobs", "not_before", "INTEGER DEFAULT 0"},
	{"jobs", "updated", "INTEGER DEFAULT 0"},
	{"jobs", "storage_id", "INTEGER DEFAULT 0"}, // storage a running job works with
	{"agents", "vm_target", "TEXT DEFAULT ''"},
	{"agents", "machine_type", "TEXT NOT NULL DEFAULT ''"},
	{"plans", "skip_volumes", "TEXT DEFAULT '[]'"},
	{"agents", "proxy", "TEXT NOT NULL DEFAULT ''"},
	{"agents", "remote", "TEXT NOT NULL DEFAULT ''"},
	{"agents", "remote_secret", "BLOB"},
	{"snapshots", "locked_until", "INTEGER NOT NULL DEFAULT 0"}, // see deletion.go
	{"users", "source", "TEXT NOT NULL DEFAULT ''"},             // '' = local, ad
	{"users", "sid", "TEXT NOT NULL DEFAULT ''"},
	{"sessions", "seen", "INTEGER NOT NULL DEFAULT 0"},
	{"sessions", "web", "INTEGER NOT NULL DEFAULT 0"}, // ends without activity
}

func migrate(db *sql.DB) error {
	for _, m := range migrations {
		rows, err := db.Query(`SELECT name FROM pragma_table_info(?)`, m.table)
		if err != nil {
			return err
		}
		found := false
		for rows.Next() {
			var n string
			rows.Scan(&n)
			if n == m.column {
				found = true
			}
		}
		rows.Close()
		if !found {
			if _, err := db.Exec(`ALTER TABLE ` + m.table + ` ADD COLUMN ` + m.column + ` ` + m.def); err != nil {
				return fmt.Errorf("%s.%s: %w", m.table, m.column, err)
			}
		}
	}
	return nil
}

func openDB(path string) (*sql.DB, error) {
	db, err := sql.Open("sqlite", "file:"+path+"?_pragma=journal_mode(WAL)&_pragma=busy_timeout(10000)&_pragma=synchronous(NORMAL)")
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(8)
	if _, err := db.Exec(schema + restoreSchema + acronisSchema + deletionSchema); err != nil {
		return nil, err
	}
	if err := migrate(db); err != nil {
		return nil, fmt.Errorf("Migration: %w", err)
	}
	if _, err := db.Exec("CREATE UNIQUE INDEX IF NOT EXISTS jobs_retry ON jobs(retry_of) WHERE retry_of>0"); err != nil {
		return nil, err
	}
	for _, q := range []string{
		`CREATE INDEX IF NOT EXISTS snapshots_job ON snapshots(job_id)`,
		`CREATE INDEX IF NOT EXISTS restore_tokens_job ON restore_tokens(job_id)`,
		// the overview, the machine list and the scheduler (every few
		// seconds) must not read the whole history with its logs
		`CREATE INDEX IF NOT EXISTS jobs_status ON jobs(status, type)`,
		`CREATE INDEX IF NOT EXISTS jobs_type ON jobs(type, status, finished)`,
		`CREATE INDEX IF NOT EXISTS jobs_agent_type ON jobs(agent_id, type)`,
		`CREATE INDEX IF NOT EXISTS snapshots_live ON snapshots(agent_id, time, deleted, kind, bytes)`,
		`CREATE INDEX IF NOT EXISTS snapshots_time ON snapshots(time, new_bytes)`,
		// 0.5.1 and older wrote the rescue code into the message
		`UPDATE jobs SET message='Wartet auf Rettungsmedium' WHERE type='restore_image' AND message LIKE 'Wartet auf Rettungsmedium (Code %'`,
	} {
		if _, err := db.Exec(q); err != nil {
			return nil, err
		}
	}
	// 0.2.0 and older could mark a successful rollout as failed
	db.Exec(`UPDATE rollouts SET status='done',message='Agent installiert und angemeldet' WHERE agent_id<>'' AND status='failed'`)
	// rollouts interrupted by a server restart are retried
	db.Exec(`UPDATE rollouts SET status='waiting',message='Server wurde neu gestartet, neuer Versuch',next_try=0 WHERE status IN ('queued','running')`)
	// server-side jobs do not survive a restart
	db.Exec(`UPDATE jobs SET status='failed',message='Server wurde neu gestartet',finished=? WHERE type IN ('verify','rescue_build','storage_move','export_file','import_file') AND status='running'`, time.Now().Unix())
	return db, nil
}

func now() int64 { return time.Now().Unix() }

func jsonStr(v any) string {
	b, _ := json.Marshal(v)
	return string(b)
}

// setting returns a stored setting, def if it is missing or empty. The
// settings form saves every field, an empty one too; empty means "the
// default" there (the placeholder shows it), not "off". Settings that can
// be switched off use 0 or have an empty default.
func (s *Server) setting(key, def string) string {
	var v string
	if err := s.db.QueryRow(`SELECT value FROM settings WHERE key=?`, key).Scan(&v); err != nil || v == "" {
		return def
	}
	return v
}

func (s *Server) settingInt(key string, def int) int {
	v, err := strconv.Atoi(s.setting(key, ""))
	if err != nil {
		return def
	}
	return v
}

func (s *Server) setSetting(key, value string) {
	s.db.Exec(`INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value`, key, value)
}

func (s *Server) audit(user, action, detail string) {
	s.db.Exec(`INSERT INTO audit(time,user,action,detail) VALUES(?,?,?,?)`, now(), user, action, detail)
	s.log.Printf("[audit] %s: %s %s", user, action, detail)
}
