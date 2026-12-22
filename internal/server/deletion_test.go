package server

import (
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
)

// signedIn creates an account and a session of the web UI for it. The
// account is older than anything in the test unless age is 0.
func signedIn(t *testing.T, s *Server, name, role string, age int64) func(method, path, body string) *httptest.ResponseRecorder {
	t.Helper()
	res, err := s.db.Exec(`INSERT INTO users(name,pw,role,created) VALUES(?,'x',?,?)`, name, role, now()-age)
	if err != nil {
		t.Fatal(err)
	}
	id, _ := res.LastInsertId()
	s.db.Exec(`INSERT INTO sessions(hash,user_id,expires,seen,web) VALUES(?,?,?,?,1)`, sha(name), id, now()+3600, now())
	return func(method, path, body string) *httptest.ResponseRecorder {
		return do(s, method, "/api/"+path, body, map[string]string{"Cookie": "bastion_session=" + name, "X-Bastion": "1"})
	}
}

func alive(s *Server, id string) bool {
	var n int
	s.db.QueryRow(`SELECT COUNT(*) FROM snapshots WHERE id=? AND deleted=0`, id).Scan(&n)
	return n == 1
}

func want(t *testing.T, w *httptest.ResponseRecorder, code int, text string) {
	t.Helper()
	if w.Code != code || !strings.Contains(w.Body.String(), text) {
		t.Fatalf("%d %s, erwartet %d %q", w.Code, strings.TrimSpace(w.Body.String()), code, text)
	}
}

func openRequest(t *testing.T, w *httptest.ResponseRecorder) deletionRequest {
	t.Helper()
	var list []deletionRequest
	json.Unmarshal(w.Body.Bytes(), &list)
	if len(list) == 0 || list[0].State != "open" {
		t.Fatalf("kein offener Antrag: %s", w.Body)
	}
	return list[0]
}

func TestDeletionNeedsSecondPerson(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,enrolled) VALUES('a1','PC-01',1)`)
	for _, id := range []string{"s1", "s2", "s3"} {
		addSnapshot(t, s, id, 0, s.defaultStorage(), []byte(id))
	}
	anna, bert := signedIn(t, s, "anna", "super", 100), signedIn(t, s, "bert", "admin", 100)
	op := signedIn(t, s, "olga", "operator", 100)

	want(t, anna("DELETE", "snapshots/s1", ""), 409, "beantragen")
	want(t, op("POST", "deletion-requests", `{"snapshot_id":"s1"}`), 403, "")
	want(t, anna("POST", "deletion-requests", `{}`), 400, "")
	want(t, anna("POST", "deletion-requests", `{"snapshot_id":"fehlt"}`), 404, "")
	want(t, anna("POST", "deletion-requests", `{"snapshot_id":"s1"}`), 200, "")
	want(t, bert("POST", "deletion-requests", `{"snapshot_id":"s1"}`), 409, "wartet schon")
	r := openRequest(t, bert("GET", "deletion-requests", ""))
	if r.Own || r.User != "anna" || !strings.Contains(r.Title, "PC-01") || r.SnapshotID != "s1" {
		t.Fatalf("Antrag: %+v", r)
	}
	path := fmt.Sprintf("deletion-requests/%d/", r.ID)
	want(t, anna("POST", path+"approve", ""), 403, "zweite Person")
	// an account made after the request does not count as a second person
	want(t, signedIn(t, s, "neu", "admin", 0)("POST", path+"approve", ""), 403, "jünger")
	want(t, op("POST", path+"approve", ""), 403, "")
	if !alive(s, "s1") {
		t.Fatal("ohne Freigabe gelöscht")
	}
	want(t, bert("POST", path+"approve", ""), 200, "")
	want(t, bert("POST", path+"approve", ""), 409, "nicht mehr offen")
	if alive(s, "s1") || !alive(s, "s2") {
		t.Fatal("nach der Freigabe muss genau s1 weg sein")
	}

	// withdrawn by the requester, rejected by the other one
	anna("POST", "deletion-requests", `{"snapshot_id":"s2"}`)
	r = openRequest(t, anna("GET", "deletion-requests", ""))
	want(t, anna("POST", fmt.Sprintf("deletion-requests/%d/reject", r.ID), ""), 200, "")
	anna("POST", "deletion-requests", `{"snapshot_id":"s2"}`)
	r = openRequest(t, anna("GET", "deletion-requests", ""))
	want(t, bert("POST", fmt.Sprintf("deletion-requests/%d/reject", r.ID), ""), 200, "")
	var states string
	s.db.QueryRow(`SELECT group_concat(state) FROM (SELECT state FROM deletion_requests ORDER BY id)`).Scan(&states)
	if states != "approved,withdrawn,rejected" || !alive(s, "s2") {
		t.Fatalf("Zustände %s", states)
	}

	// removing a machine with its backups goes the same way
	want(t, anna("DELETE", "agents/a1?snapshots=1", ""), 200, `"requested":true`)
	if !alive(s, "s2") || !alive(s, "s3") {
		t.Fatal("Sicherungen mit dem System gelöscht, ohne Freigabe")
	}
	r = openRequest(t, bert("GET", "deletion-requests", ""))
	want(t, bert("POST", fmt.Sprintf("deletion-requests/%d/approve", r.ID), ""), 200, "")
	if alive(s, "s2") || alive(s, "s3") {
		t.Fatal("Sicherungen des Systems noch da")
	}
}

func TestApprovalSwitch(t *testing.T) {
	s := testServer(t)
	anna, bert := signedIn(t, s, "anna", "super", 100), signedIn(t, s, "bert", "admin", 100)
	want(t, anna("PUT", "settings", `{"delete_approval":"0"}`), 409, "zweiten Administrators")
	want(t, bert("POST", "deletion-requests", `{"approval_off":true}`), 403, "Superadministrator")
	want(t, anna("POST", "deletion-requests", `{"approval_off":true}`), 200, "")
	r := openRequest(t, bert("GET", "deletion-requests", ""))
	want(t, bert("POST", fmt.Sprintf("deletion-requests/%d/approve", r.ID), ""), 200, "")
	if s.approvalNeeded() {
		t.Fatal("noch eingeschaltet")
	}
	addSnapshot(t, s, "s1", 0, s.defaultStorage(), []byte("x"))
	want(t, bert("DELETE", "snapshots/s1", ""), 200, "")
	want(t, bert("PUT", "settings", `{"delete_approval":"1"}`), 403, "")
	want(t, anna("PUT", "settings", `{"delete_approval":"1"}`), 200, "")
	// an unchanged protected value in a form is no change
	want(t, bert("PUT", "settings", `{"delete_approval":"1","max_parallel_backups":"4"}`), 200, "")
	want(t, bert("PUT", "settings", `{"lock_days":"0","ldap_fingerprints":"AB"}`), 403, "")
}

// Two decisions at the same moment: one counts.
func TestDecisionOnce(t *testing.T) {
	s := testServer(t)
	addSnapshot(t, s, "s1", 0, s.defaultStorage(), []byte("x"))
	anna, bert := signedIn(t, s, "anna", "admin", 100), signedIn(t, s, "bert", "admin", 100)
	anna("POST", "deletion-requests", `{"snapshot_id":"s1"}`)
	r := openRequest(t, bert("GET", "deletion-requests", ""))
	var wg sync.WaitGroup
	codes := make([]int, 8)
	for i := range codes {
		wg.Add(1)
		go func() {
			defer wg.Done()
			verb := []string{"approve", "reject"}[i%2]
			codes[i] = bert("POST", fmt.Sprintf("deletion-requests/%d/%s", r.ID, verb), "").Code
		}()
	}
	wg.Wait()
	ok := 0
	for _, c := range codes {
		if c == 200 {
			ok++
		}
	}
	var state string
	s.db.QueryRow(`SELECT state FROM deletion_requests WHERE id=?`, r.ID).Scan(&state)
	if ok != 1 || (state == "approved") == alive(s, "s1") {
		t.Fatalf("%v, Antrag %s, Sicherung da: %v", codes, state, alive(s, "s1"))
	}
}

func TestLockPeriod(t *testing.T) {
	s := testServer(t)
	if s.lockUntil(1000) != 0 {
		t.Fatal("ohne Einstellung gesperrt")
	}
	s.setSetting("lock_days", "7")
	if s.lockUntil(1000) != 1000+7*86400 {
		t.Fatal(s.lockUntil(1000))
	}
	s.setSetting("delete_approval", "0")
	anna := signedIn(t, s, "anna", "super", 100)
	s.db.Exec(`INSERT INTO plans(id,name,kind,schedule,keep_last,keep_daily,keep_weekly,keep_monthly,created) VALUES(1,'P','files','',1,0,0,0,1)`)
	s.db.Exec(`INSERT INTO agents(id,hostname,enrolled) VALUES('a1','PC-01',1)`)
	for i, id := range []string{"alt", "zu", "neu"} {
		addSnapshot(t, s, id, 1, s.defaultStorage(), []byte(id))
		s.db.Exec(`UPDATE snapshots SET time=? WHERE id=?`, 1000+i, id)
	}
	s.db.Exec(`UPDATE snapshots SET locked_until=? WHERE id='zu'`, now()+3600)
	// a shorter period afterwards does not open what is locked
	want(t, anna("PUT", "settings", `{"lock_days":"0"}`), 200, "")
	want(t, anna("DELETE", "snapshots/zu", ""), 409, "gesperrt")
	s.applyRetention("a1", 1, "neu")
	if alive(s, "alt") || !alive(s, "zu") || !alive(s, "neu") {
		t.Fatal("Aufbewahrungsregel: alt weg, zu und neu bleiben")
	}
	want(t, anna("DELETE", "agents/a1?snapshots=1", ""), 200, `"locked":1`)
	if !alive(s, "zu") || alive(s, "neu") {
		t.Fatal("mit dem System: nur die gesperrte bleibt")
	}
	s.setSetting("delete_approval", "1")
	want(t, anna("POST", "deletion-requests", `{"snapshot_id":"zu"}`), 409, "gesperrt")
	s.db.Exec(`UPDATE snapshots SET locked_until=? WHERE id='zu'`, now()-1)
	want(t, anna("POST", "deletion-requests", `{"snapshot_id":"zu"}`), 200, "")
	// a rule removes the backup before anybody decides
	s.db.Exec(`UPDATE snapshots SET deleted=1 WHERE id='zu'`)
	if w := anna("GET", "deletion-requests", ""); !strings.Contains(w.Body.String(), `"state":"gone"`) {
		t.Fatal(w.Body)
	}
}
