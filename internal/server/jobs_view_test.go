package server

import "testing"

// A restore check runs on the server; the job list names the machine whose
// backup it checks so two checks can be told apart.
func TestJobListNamesCheckedBackup(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled,last_seen) VALUES('a1','files-01','x',?,?)`, now(), now())
	if _, err := s.db.Exec(`INSERT INTO snapshots(id,agent_id,time,kind,data) VALUES('s1','a1',?,'files','{}')`, now()); err != nil {
		t.Fatal(err)
	}
	s.db.Exec(`INSERT INTO jobs(agent_id,type,status,created,snapshot_id) VALUES('','verify','success',?,'s1')`, now())
	s.db.Exec(`INSERT INTO jobs(agent_id,type,status,created) VALUES('a1','backup','success',?)`, now())
	got := map[string]jobRow{}
	for _, j := range s.queryJobs(`WHERE 1=1`, nil, 10) {
		got[j.Type] = j
	}
	if v := got["verify"]; v.Hostname != "Server" || v.SnapHost != "files-01" {
		t.Errorf("Prüfung: Maschine %q, Backup von %q", v.Hostname, v.SnapHost)
	}
	if b := got["backup"]; b.SnapHost != "" {
		t.Errorf("Backup: snapshot_host %q, erwartet leer", b.SnapHost)
	}
}
