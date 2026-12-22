package server

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"math/rand"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"bastion/internal/bundle"
	"bastion/internal/repo"
)

const filePass = "Umlaut-Passwört 1"

func upload(s *Server, name, query, pass string, body []byte) *httptest.ResponseRecorder {
	r := httptest.NewRequest("POST", "/api/import-file"+query, bytes.NewReader(body))
	r.Header.Set("Cookie", "bastion_session="+name)
	r.Header.Set("X-Bastion", "1")
	r.Header.Set("X-Bastion-Passphrase", base64.StdEncoding.EncodeToString([]byte(pass)))
	w := httptest.NewRecorder()
	s.Handler().ServeHTTP(w, r)
	return w
}

// A backup leaves one server as a file and is complete on another one.
func TestExportImport(t *testing.T) {
	a, b := testServer(t), testServer(t)
	a.db.Exec(`INSERT INTO agents(id,hostname,os,enrolled) VALUES('a1','PC-01','linux',1)`)
	content := bytes.Repeat([]byte("Inhalt "), 5000)
	addSnapshot(t, a, "s1", 0, a.defaultStorage(), content)
	rita, olga := signedIn(t, a, "rita", "restore", 9), signedIn(t, a, "olga", "operator", 9)

	body, _ := json.Marshal(map[string]string{"passphrase": filePass})
	want(t, olga("POST", "snapshots/s1/export", string(body)), 403, "")
	want(t, rita("POST", "snapshots/s1/export", `{"passphrase":"kurz"}`), 400, "mindestens")
	want(t, rita("POST", "snapshots/fehlt/export", string(body)), 404, "")
	order := func() string {
		w := rita("POST", "snapshots/s1/export", string(body))
		want(t, w, 200, "/api/exports/")
		var v struct{ URL string }
		json.Unmarshal(w.Body.Bytes(), &v)
		return strings.TrimPrefix(v.URL, "/api/")
	}
	url := order()
	want(t, signedIn(t, a, "rolf", "restore", 9)("GET", url, ""), 404, "abgelaufen") // not theirs
	w := rita("GET", order(), "")
	want(t, w, 200, "")
	file := w.Body.Bytes()
	if !strings.Contains(w.Header().Get("Content-Disposition"), "PC-01_") || bytes.Contains(file, []byte("PC-01")) {
		t.Error("Dateiname fehlt oder Inhalt ist nicht verschlüsselt")
	}

	signedIn(t, b, "anna", "admin", 9)
	signedIn(t, b, "otto", "operator", 9)
	want(t, upload(b, "otto", "", filePass, file), 403, "")
	want(t, upload(b, "anna", "", "falsch", file), 400, "Passwort falsch")
	want(t, upload(b, "anna", "?target=fehlt", filePass, file), 400, "Zielsystem")
	want(t, upload(b, "anna", "", filePass, file[:len(file)-40]), 400, "unvollständig")
	if alive(b, "s1") {
		t.Fatal("abgeschnittene Datei angenommen")
	}
	want(t, upload(b, "anna", "?check=1", "falsch", file[:len(file)-40]), 400, "Passwort falsch")
	want(t, upload(b, "anna", "?check=1", filePass, file[:len(file)-40]), 200, "PC-01")
	b.gcRunning = true
	want(t, upload(b, "anna", "", filePass, file), 409, "Bereinigung")
	b.gcRunning = false
	want(t, upload(b, "anna", "", filePass, file), 200, "job_id")
	want(t, upload(b, "anna", "", filePass, file), 400, "schon vorhanden")

	snap, err := b.loadSnapshot("s1")
	if err != nil {
		t.Fatal(err)
	}
	var host string
	var imported int
	b.db.QueryRow(`SELECT hostname,imported FROM agents WHERE id=?`, snap.AgentID).Scan(&host, &imported)
	if host != "PC-01" || imported != 1 {
		t.Errorf("Zuordnung: %q %d", host, imported)
	}
	if got := do(b, "GET", "/api/snapshots/s1/download?vol=D:&path=daten/a.txt", "", map[string]string{"Cookie": "bastion_session=anna"}); !bytes.Equal(got.Body.Bytes(), content) {
		t.Errorf("Inhalt nach dem Import: %d %d Bytes", got.Code, got.Body.Len())
	}

	// deleted here, then taken back from the file into its own machine
	a.db.Exec(`UPDATE snapshots SET deleted=1 WHERE id='s1'`)
	signedIn(t, a, "admin2", "admin", 9)
	want(t, upload(a, "admin2", "", filePass, file), 200, "")
	if snap, err := a.loadSnapshot("s1"); err != nil || snap.AgentID != "a1" {
		t.Errorf("zurückgeholt: %v", err)
	}
}

// Export into a folder of the server and import from there.
func TestExportFolder(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,enrolled) VALUES('a1','PC-01','linux',1)`)
	addSnapshot(t, s, "s1", 0, s.defaultStorage(), []byte("kurz"))
	anna, rita := signedIn(t, s, "anna", "admin", 9), signedIn(t, s, "rita", "restore", 9)
	dir := t.TempDir()
	body := func(folder string) string {
		return jsonStr(map[string]string{"passphrase": filePass, "folder": folder})
	}
	want(t, rita("POST", "snapshots/s1/export", body(dir)), 403, "nur Administratoren")
	want(t, anna("POST", "snapshots/s1/export", body(filepath.Join(dir, "fehlt"))), 400, "nicht vorhanden")
	want(t, anna("POST", "snapshots/s1/export", body(dir)), 200, "job_id")
	s.bgRunning.Wait()
	files, _ := filepath.Glob(filepath.Join(dir, "*"))
	if len(files) != 1 || filepath.Ext(files[0]) != bundle.Ext {
		t.Fatalf("im Ordner: %v", files)
	}
	want(t, anna("POST", "snapshots/s1/export", body(dir)), 409, "schon vorhanden")
	r, err := bundle.Open(files[0], filePass)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.Verify(nil); err != nil {
		t.Error(err)
	}
	r.Close()

	s.db.Exec(`UPDATE snapshots SET deleted=1 WHERE id='s1'`)
	want(t, upload(s, "anna", "?path="+files[0], filePass, nil), 200, "job_id")
	s.bgRunning.Wait()
	var status, title string
	for _, j := range s.queryJobs(`WHERE j.type='import_file'`, nil, 1) {
		status, title = j.Status, j.Title
	}
	if !alive(s, "s1") || status != "success" || title != "Import PC-01" {
		t.Errorf("Import vom Server: %q %q", status, title)
	}
	os.WriteFile(files[0], []byte("etwas anderes"), 0o600)
	want(t, upload(s, "anna", "?path="+files[0], filePass, nil), 400, "keine Bastion-Exportdatei")
}

// Through the real HTTP server: a file larger than the limit for requests
// gets in, and a failing export does not look like a complete download.
func TestExportOverHTTP(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,enrolled) VALUES('a1','PC-01','linux',1)`)
	big := make([]byte, maxJSONBody+1<<20)
	rand.New(rand.NewSource(1)).Read(big)
	addSnapshot(t, s, "s1", 0, s.defaultStorage(), big)
	addSnapshot(t, s, "s2", 0, s.defaultStorage(), []byte("defekt"))
	broken, _ := s.loadSnapshot("s2")
	broken.Volumes[0].Tree = append(broken.Volumes[0].Tree, repo.Hash([]byte("fehlt")))
	s.db.Exec(`UPDATE snapshots SET data=? WHERE id='s2'`, jsonStr(broken))
	signedIn(t, s, "anna", "admin", 9)
	hs := httptest.NewServer(logRequests(s.log, s.Handler()))
	defer hs.Close()
	send := func(method, path string, body []byte) (int, []byte, error) {
		r, _ := http.NewRequest(method, hs.URL+path, bytes.NewReader(body))
		r.Header.Set("Cookie", "bastion_session=anna")
		r.Header.Set("X-Bastion", "1")
		r.Header.Set("X-Bastion-Passphrase", base64.StdEncoding.EncodeToString([]byte(filePass)))
		resp, err := http.DefaultClient.Do(r)
		if err != nil {
			return 0, nil, err
		}
		defer resp.Body.Close()
		b, err := io.ReadAll(resp.Body)
		return resp.StatusCode, b, err
	}
	download := func(id string) ([]byte, error) {
		_, b, _ := send("POST", "/api/snapshots/"+id+"/export", []byte(jsonStr(map[string]string{"passphrase": filePass})))
		var v struct{ URL string }
		if json.Unmarshal(b, &v); v.URL == "" {
			t.Fatalf("kein Download für %s: %s", id, b)
		}
		code, b, err := send("GET", v.URL, nil)
		if err == nil && code != 200 { // the client repeats a request that was cut off
			err = fmt.Errorf("%d %s", code, b)
		}
		return b, err
	}
	if _, err := download("s2"); err == nil {
		t.Error("abgebrochener Export sieht vollständig aus")
	}
	file, err := download("s1")
	if err != nil {
		t.Fatal(err)
	}
	s.db.Exec(`UPDATE snapshots SET deleted=1`)
	if code, b, err := send("POST", "/api/import-file", file); code != 200 {
		t.Errorf("Hochladen: %d %s %v", code, b, err)
	}
}
