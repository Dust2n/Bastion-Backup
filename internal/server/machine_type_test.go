package server

import (
	"encoding/json"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestMachineType(t *testing.T) {
	s := testServer(t)
	if _, err := s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,version,enrolled,vm_target) VALUES ('a','host','windows','amd64','1',1,'{"kind":"hyperv"}')`); err != nil {
		t.Fatal(err)
	}
	u := &user{Name: "test"}
	for _, tc := range []struct {
		body       string
		code       int
		typ, group string
	}{
		{`{"machine_type":"pc","group":" Büro "}`, 200, "pc", "Büro"},
		{`{"machine_type":"other","group":"wrong"}`, 400, "pc", "Büro"},
		{`{"group":"Neu"}`, 200, "pc", "Neu"},
		{`{"machine_type":"vm"}`, 200, "vm", "Neu"},
		{`{"machine_type":"server"}`, 200, "server", "Neu"},
		{`{"machine_type":""}`, 200, "", "Neu"},
	} {
		r := httptest.NewRequest("PATCH", "/api/agents/a", strings.NewReader(tc.body))
		r.SetPathValue("id", "a")
		w := httptest.NewRecorder()
		s.handleAgentPatch(w, r, u)
		if w.Code != tc.code {
			t.Fatalf("%s: %d %s", tc.body, w.Code, w.Body.String())
		}
		list := httptest.NewRecorder()
		s.handleAgents(list, r, u)
		var rows []agentRow
		if err := json.Unmarshal(list.Body.Bytes(), &rows); err != nil || len(rows) != 1 {
			t.Fatalf("list: %v %s", err, list.Body.String())
		}
		detail := httptest.NewRecorder()
		s.handleAgent(detail, r, u)
		var data struct{ Agent agentRow }
		if err := json.Unmarshal(detail.Body.Bytes(), &data); err != nil {
			t.Fatal(err)
		}
		for _, a := range []agentRow{rows[0], data.Agent} {
			if a.MachineType != tc.typ || a.Group != tc.group || !a.Hypervisor {
				t.Fatalf("%s: %+v", tc.body, a)
			}
		}
	}
}
