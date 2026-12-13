package server

import (
	"bastion/internal/proto"
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"
)

func retryFixture(t *testing.T) (*Server, int64) {
	t.Helper()
	s := testServer(t)
	if _, err := s.db.Exec("INSERT INTO agents(id,hostname,last_seen) VALUES('a','host',?)", now()); err != nil {
		t.Fatal(err)
	}
	id, err := s.enqueue("a", 0, proto.JobBackup, proto.BackupParams{Kind: proto.KindVM, Paths: []string{"db1"}}, "operator")
	if err != nil {
		t.Fatal(err)
	}
	if j, err := s.dispatch("a"); err != nil || j == nil {
		t.Fatal(err)
	}
	return s, id
}

func TestAutomaticBackupRetry(t *testing.T) {
	s, id := retryFixture(t)
	r := httptest.NewRequest("POST", "/", strings.NewReader(`{"message":"upload: connection reset by peer"}`))
	r.SetPathValue("id", fmt.Sprint(id))
	w := httptest.NewRecorder()
	s.handleResult(w, r, &principal{AgentID: "a"})
	if w.Code != 200 {
		t.Fatal(w.Body.String())
	}
	jobs := s.queryJobs("", nil, 10)
	if len(jobs) != 2 || jobs[0].RetryOf != id || jobs[1].RetryID != jobs[0].ID || jobs[0].NotBefore < now()+295 || jobs[1].Status != "failed" {
		t.Fatalf("jobs %+v", jobs)
	}
	if j, err := s.dispatch("a"); j != nil || err != nil {
		t.Fatal("too early", err)
	}
	s.db.Exec("UPDATE jobs SET not_before=0")
	j, err := s.dispatch("a")
	if j == nil || err != nil {
		t.Fatal(err)
	}
	var bp proto.BackupParams
	if json.Unmarshal(j.Params, &bp) != nil || bp.Kind != "vm" || len(bp.Paths) != 1 || bp.Paths[0] != "db1" {
		t.Fatal("lost VM selection")
	}
	s.closeForgottenJobs("a", 0)
	if len(s.queryJobs("", nil, 10)) != 2 {
		t.Fatal("retry limit ignored")
	}
}

func TestRetryGuard(t *testing.T) {
	s, id := retryFixture(t)
	for _, cmd := range []string{"UPDATE jobs SET type='restore_vm',status='failed'", "UPDATE jobs SET type='backup',status='success'", "UPDATE jobs SET status='canceled'", "UPDATE jobs SET status='failed',cancel=1", "UPDATE jobs SET cancel=0,snapshot_id='saved'"} {
		if _, err := s.db.Exec(cmd); err != nil {
			t.Fatal(err)
		}
		if _, err := s.retryBackup(id, "op", false); err == nil {
			t.Fatal(cmd)
		}
	}
	s.db.Exec("UPDATE jobs SET snapshot_id=''")
	s.setSetting("backup_retries", "0")
	s.retryAfterDisconnect(id)
	if len(s.queryJobs("", nil, 10)) != 1 {
		t.Fatal("automatic retry disabled")
	}
	var wg sync.WaitGroup
	for i := 0; i < 5; i++ {
		wg.Add(1)
		go func() { defer wg.Done(); s.retryBackup(id, "op", false) }()
	}
	wg.Wait()
	jobs := s.queryJobs("", nil, 10)
	if len(jobs) != 2 || jobs[0].RetryOf != id || jobs[0].NotBefore != 0 {
		t.Fatal("manual retry", jobs)
	}
	s.db.Exec("INSERT INTO snapshots(id,job_id) VALUES('snap',?)", id)
	if job, err := s.dispatch("a"); err != nil || job != nil {
		t.Fatal("duplicate snapshot", err)
	}
	if s.queryJobs("", nil, 1)[0].Status != "canceled" {
		t.Fatal("late snapshot")
	}
	if connectionFailure("Zugriff verweigert") || validSetting("backup_retries", "4") == nil {
		t.Fatal("invalid retry policy")
	}
}

func TestJobFiltersAndThroughput(t *testing.T) {
	s, id := retryFixture(t)
	s.db.Exec("UPDATE jobs SET created=100")
	for query, want := range map[string]int{"agent=a&type=backup&from=100&until=101": 1, "type=restore_vm": 0, "until=100": 0, "from=101": 0, "agent=b": 0} {
		w := httptest.NewRecorder()
		s.handleJobs(w, httptest.NewRequest("GET", "/api/jobs?"+query, nil), nil)
		var jobs []jobRow
		if json.Unmarshal(w.Body.Bytes(), &jobs) != nil || len(jobs) != want {
			t.Fatal(query, w.Body.String())
		}
	}
	defer forgetSpeed(id)
	s.trackSpeed(id, 0, 10000)
	for i := int64(1); i <= 70; i++ {
		speedMu.Lock()
		speeds[id].at = time.Now().Add(-time.Second)
		speedMu.Unlock()
		s.trackSpeed(id, i*100, 10000)
	}
	if rates := jobRates(id); len(rates) != 60 || rates[59].Rate <= 0 {
		t.Fatal("bad rates")
	}
	if _, eta := jobSpeed(id, 7000, 10000); eta == 0 {
		t.Fatal("no ETA")
	}
}
