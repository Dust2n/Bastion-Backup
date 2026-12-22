package server

import (
	"bytes"
	"encoding/json"
	"io/fs"
	"net/http/httptest"
	"testing"
	"time"
)

func TestJobTitle(t *testing.T) {
	s := testServer(t)
	at := time.Date(2026, 12, 22, 2, 22, 0, 0, time.Local).Unix()
	s.db.Exec(`INSERT INTO agents(id,hostname) VALUES('erp','ERP01'),('hv','HV01'),('esx','ESX03')`)
	s.db.Exec(`INSERT INTO snapshots(id,agent_id,kind,time,data) VALUES('img','erp','image',?,'{}'),('vm','hv','vm',?,'{}')`, at, at)
	for _, c := range []struct{ typ, agent, params, want string }{
		{"restore_vm", "hv", `{"snapshot_id":"img","name":"ERP-Test"}`, "ERP01 als VM ERP-Test wiederherstellen"},
		{"restore_vm", "hv", `{"snapshot_id":"vm","volume":"DB01","name":"DB01"}`, "VM DB01 wiederherstellen"},
		{"restore_vm", "hv", `{"snapshot_id":"vm","volume":"DB01","name":"DB02"}`, "VM DB01 als DB02 wiederherstellen"},
		{"restore_vm", "hv", `{"snapshot_id":"vm","volume":"DB01","name":"DB01","restore_mode":"replace"}`, "VM DB01 durch Stand vom 22.12. 02:22 ersetzen"},
		{"restore_vm", "hv", `{"snapshot_id":"weg","name":"X"}`, ""},
		{"restore_image", "erp", `{"snapshot_id":"img"}`, "System vom 22.12. 02:22 wiederherstellen"},
		{"restore_image", "hv", `{"snapshot_id":"img"}`, "System von ERP01 vom 22.12. 02:22 wiederherstellen"},
		{"restore_image", "hv", `{"snapshot_id":"vm","volume":"DB01"}`, "VM DB01 vom 22.12. 02:22 wiederherstellen"},
		{"restore_files", "erp", `{"snapshot_id":"img","volume":"C:","paths":["Users/a/Brief.docx"]}`, "Brief.docx wiederherstellen"},
		{"restore_files", "erp", `{"snapshot_id":"img","volume":"C:","paths":["a","b"]}`, "2 Dateien und Ordner wiederherstellen"},
		{"restore_files", "erp", `{"snapshot_id":"img","volume":"C:"}`, "C: komplett wiederherstellen"},
		{"test_vm", "hv", `{"snapshot_id":"img","volume":"ERP01","vm":"@image"}`, "Starttest ERP01"},
		{"test_vm", "hv", `{"snapshot_id":"vm","volume":"DB01"}`, "Starttest VM DB01"},
		{"import_image", "hv", `{"archive":"E:\\Acronis\\ERP-Voll.tibx"}`, "Import ERP-Voll.tibx"},
		{"update", "hv", `{"version":"1.2","path":"/x"}`, "Agent-Update auf 1.2"},
		{"vmware_attach", "hv", `{"agent_id":"esx"}`, "VMware-Host ESX03 verbinden"},
		{"verify", "", `{"snapshot":"img"}`, ""},
		{"backup", "erp", "", ""},
	} {
		if got := s.jobTitle(c.typ, c.agent, c.params); got != c.want {
			t.Errorf("%s %s: %q statt %q", c.typ, c.params, got, c.want)
		}
	}
	id, _ := s.enqueue("hv", 0, "restore_vm", map[string]string{"snapshot_id": "img", "name": "ERP-Test"}, "t")
	if j := s.queryJobs("WHERE j.id=?", []any{id}, 1); len(j) != 1 || j[0].Title != "ERP01 als VM ERP-Test wiederherstellen" {
		t.Errorf("Liste ohne Titel: %+v", j)
	}
}

// A new build of the web UI must still have the one place for job names.
func TestWebScriptShowsTitle(t *testing.T) {
	sub, _ := fs.Sub(webFS, "web")
	path, js := webScript(sub)
	if n := bytes.Count(js, []byte(".title||")); path == "" || n < 1 || !bytes.Contains(js, []byte("t=>t.title||")) {
		t.Fatalf("Auftragstitel fehlt in %q", path)
	}
	if n := bytes.Count(js, []byte(`"/favicon.svg"`)); n != 1 || bytes.Contains(js, []byte("aria-label='Bastion%20Backup")) {
		t.Errorf("Symbol nicht ersetzt: %d Treffer", n)
	}
}

// A machine that only exists through an import has no agent version.
func TestImportedMachineListed(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,imported) VALUES('imp','ALT-PC','windows','amd64','',1,1)`)
	s.db.Exec(`INSERT INTO snapshots(id,agent_id,kind,time,data) VALUES('s1','imp','image',10,'{}')`)
	w := httptest.NewRecorder()
	s.handleAgents(w, httptest.NewRequest("GET", "/api/agents", nil), &user{})
	var list []agentRow
	json.Unmarshal(w.Body.Bytes(), &list)
	if len(list) != 1 || !list[0].Imported || list[0].LastBackup != 10 || list[0].Snapshots != 1 || list[0].Update {
		t.Errorf("Rechnerliste: %s", w.Body)
	}
	r := httptest.NewRequest("GET", "/api/agents/imp", nil)
	r.SetPathValue("id", "imp")
	w = httptest.NewRecorder()
	s.handleAgent(w, r, &user{})
	if w.Code != 200 {
		t.Errorf("Detailseite: %d %s", w.Code, w.Body)
	}
	if st := s.monitorStatus(); len(st.Agents) != 0 {
		t.Errorf("Monitoring überwacht einen importierten Rechner: %+v", st.Agents)
	}
}
