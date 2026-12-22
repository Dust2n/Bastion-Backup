package server

import (
	"encoding/json"
	"io/fs"
	"net/http/httptest"
	"strings"
	"testing"

	"bastion/internal/proto"
)

func TestWebextServed(t *testing.T) {
	s := testServer(t)
	get := func(path string) *httptest.ResponseRecorder {
		w := httptest.NewRecorder()
		s.Handler().ServeHTTP(w, httptest.NewRequest("GET", path, nil))
		return w
	}
	page := get("/")
	if page.Code != 200 || !strings.Contains(page.Body.String(), `src="/ext/main.js"`) || !strings.Contains(page.Body.String(), `id="root"`) {
		t.Fatalf("Startseite ohne Zusatzmodule: %d %s", page.Code, page.Body)
	}
	if page.Header().Get("Content-Security-Policy") == "" || !strings.HasPrefix(page.Header().Get("Content-Type"), "text/html") {
		t.Fatalf("Kopfzeilen fehlen: %v", page.Header())
	}
	files, _ := fs.ReadDir(webextFS, "webext")
	for _, f := range files {
		w := get("/ext/" + f.Name())
		if w.Code != 200 || w.Body.Len() == 0 {
			t.Errorf("%s: %d", f.Name(), w.Code)
		}
		if strings.HasSuffix(f.Name(), ".js") && !strings.HasPrefix(w.Header().Get("Content-Type"), "text/javascript") {
			t.Errorf("%s als %q ausgeliefert", f.Name(), w.Header().Get("Content-Type"))
		}
	}
	if w := get("/ext/fehlt.js"); w.Code != 404 {
		t.Errorf("fehlende Datei: %d", w.Code)
	}
}

func TestBootTestList(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,enrolled) VALUES('pc','PC-01','windows',1),('leer','PC-02','windows',1)`)
	s.db.Exec(`INSERT INTO snapshots(id,agent_id,kind,time,data) VALUES('s1','pc','image',10,'{}')`)
	s.db.Exec(`INSERT INTO boot_rules(source,vm,target,storage,weekday,clock) VALUES('pc','@image','hv','',0,'05:30'),('leer','@check-files','','',-1,'04:00'),('weg','@image','hv','',0,'05:30')`)
	s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created) VALUES('hv','test_vm','failed','{"source":"pc","vm":"@image"}',1),('hv','test_vm','success','{"source":"pc","vm":"@image"}',2)`)
	w := httptest.NewRecorder()
	s.handleBootTestList(w, httptest.NewRequest("GET", "/api/boot-tests/list", nil), &user{})
	var got struct {
		Tests []struct {
			Source, VM string
			Available  bool
			Rule       *bootRule
			Last       *struct{ Status string }
		}
	}
	if err := json.Unmarshal(w.Body.Bytes(), &got); err != nil {
		t.Fatal(err, w.Body)
	}
	if len(got.Tests) != 3 {
		t.Fatalf("3 Tests erwartet (das entfernte System nicht): %s", w.Body)
	}
	for _, x := range got.Tests {
		switch x.Source + x.VM {
		case "pc" + proto.ImageTest:
			if !x.Available || x.Rule == nil || x.Rule.Clock != "05:30" || x.Last == nil || x.Last.Status != "success" {
				t.Errorf("Starttest: %+v", x)
			}
		case "pc@check-image":
			if !x.Available || x.Rule != nil || x.Last != nil {
				t.Errorf("Prüfung: %+v", x)
			}
		case "leer@check-files":
			if x.Available || x.Rule == nil || x.Rule.Day != -1 {
				t.Errorf("Zeitplan ohne Sicherung: %+v", x)
			}
		default:
			t.Errorf("unerwartet: %+v", x)
		}
	}
}

func TestIdentityNotices(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,enrolled) VALUES('alt','PC-01',1)`)
	s.db.Exec(`INSERT INTO agents(id,hostname,enrolled,replaces) VALUES('neu','PC-01',?,'alt')`, now())
	s.db.Exec(`INSERT INTO agents(id,hostname,enrolled,clone_of) VALUES('klon','PC-01',?,'alt'),('frueher','PC-01',1,'alt')`, now())
	s.db.Exec(`INSERT INTO agents(id,hostname,enrolled,clone_seen,clone_info) VALUES('doppelt','PC-03',1,?,'{"ips":["10.0.0.9"]}')`, now())
	s.db.Exec(`INSERT INTO snapshots(id,agent_id,kind,time,data) VALUES('s1','alt','image',10,'{}')`)
	w := httptest.NewRecorder()
	s.handleIdentityNotices(w, httptest.NewRequest("GET", "/api/identity-notices", nil), &user{})
	var got []struct {
		Kind, ID string
		IPs      []string
		Other    struct {
			ID        string
			Snapshots int
		}
	}
	if err := json.Unmarshal(w.Body.Bytes(), &got); err != nil {
		t.Fatal(err, w.Body)
	}
	if len(got) != 3 || got[0].Kind != "replaces" || got[0].ID != "neu" || got[0].Other.ID != "alt" || got[0].Other.Snapshots != 1 ||
		got[1].Kind != "clone" || got[1].ID != "klon" || got[2].Kind != "unsplit" || got[2].IPs[0] != "10.0.0.9" {
		t.Fatalf("Hinweise: %s", w.Body)
	}
}
