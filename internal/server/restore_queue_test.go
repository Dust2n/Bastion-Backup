package server

import (
	"strings"
	"testing"

	"bastion/internal/proto"
)

// A restore for a machine that stays offline must not start days later.
func TestQueuedRestoresExpire(t *testing.T) {
	s := testServer(t)
	old := now() - (restoreQueueHours+1)*3600
	ins := func(typ, status string, created int64) int64 {
		res, err := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,created) VALUES('weg',?,?,?)`, typ, status, created)
		if err != nil {
			t.Fatal(err)
		}
		id, _ := res.LastInsertId()
		s.db.Exec(`INSERT INTO restore_tokens(hash,job_id,snapshot_id,agent_id,expires) VALUES(?,?,'snap','weg',?)`, typ+status+strings.Repeat("x", int(id)), id, now()+48*3600)
		return id
	}
	files := ins(proto.JobRestoreFiles, "queued", old)
	image := ins(proto.JobRestoreImage, "queued", old)
	vm := ins(proto.JobRestoreVM, "queued", old)
	fresh := ins(proto.JobRestoreFiles, "queued", now()-3600)
	running := ins(proto.JobRestoreImage, "running", old)
	media := ins(proto.JobRestoreImage, "waiting", now()-3600)
	backup := ins(proto.JobBackup, "queued", old)

	s.expireQueuedRestores()

	state := func(id int64) (status, msg string, tokens int) {
		s.db.QueryRow(`SELECT status,COALESCE(message,'') FROM jobs WHERE id=?`, id).Scan(&status, &msg)
		s.db.QueryRow(`SELECT COUNT(*) FROM restore_tokens WHERE job_id=?`, id).Scan(&tokens)
		return
	}
	for name, id := range map[string]int64{"Dateien": files, "Image": image, "VM": vm} {
		if st, msg, tok := state(id); st != "failed" || !strings.Contains(msg, "nicht abgeholt") || tok != 0 {
			t.Errorf("%s: status=%s message=%q tokens=%d", name, st, msg, tok)
		}
	}
	for name, want := range map[string]struct {
		id     int64
		status string
	}{"frisch": {fresh, "queued"}, "laufend": {running, "running"}, "Rettungsmedium": {media, "waiting"}, "Backup": {backup, "queued"}} {
		if st, _, tok := state(want.id); st != want.status || tok != 1 {
			t.Errorf("%s: status=%s tokens=%d, erwartet %s mit Token", name, st, tok, want.status)
		}
	}
}

// The job page says from the start that a waiting restore gives up.
func TestRestoreWaitingMessage(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,secret_hash,enrolled,last_seen) VALUES('weg','weg','x',?,?)`, now()-86400, now()-86400)
	restore, err := s.enqueue("weg", 0, proto.JobRestoreFiles, proto.RestoreFilesParams{}, "test")
	if err != nil {
		t.Fatal(err)
	}
	update, err := s.enqueue("weg", 0, proto.JobUpdate, proto.UpdateParams{}, "test")
	if err != nil {
		t.Fatal(err)
	}
	msg := func(id int64) (m string) {
		s.db.QueryRow(`SELECT message FROM jobs WHERE id=?`, id).Scan(&m)
		return
	}
	if m := msg(restore); !strings.Contains(m, "verfällt nach 24 Stunden") {
		t.Errorf("Wiederherstellung: %q", m)
	}
	if m := msg(update); m != "wartet, bis der Rechner online ist" {
		t.Errorf("Update: %q", m)
	}
}
