package server

import (
	"bytes"
	"encoding/json"
	"net/http/httptest"
	"strings"
	"testing"

	"bastion/internal/proto"
)

// A VMware host becomes a machine of its own that its proxy polls for.
// Secret and password reach the proxy only with the attach job handed out.
func TestVMwareHost(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen) VALUES('prx','HV01','windows','amd64',?,?,?)`, sha("x"), now(), now())
	s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen,imported) VALUES('imp','ALT','windows','amd64','',?,?,1)`, now(), now())
	admin := &user{Name: "admin", Role: "admin"}
	post := func(body any) *httptest.ResponseRecorder {
		b, _ := json.Marshal(body)
		rec := httptest.NewRecorder()
		s.handleVMwareCreate(rec, httptest.NewRequest("POST", "/api/vmware", bytes.NewReader(b)), admin)
		return rec
	}
	if rec := post(map[string]any{"host": "esx", "user": "root", "password": "pw", "proxy": "imp"}); rec.Code != 400 {
		t.Fatalf("importierter Eintrag als Proxy angenommen: %d", rec.Code)
	}
	if rec := post(map[string]any{"host": "esx", "user": "root", "proxy": "prx"}); rec.Code != 400 {
		t.Fatalf("ohne Passwort angenommen: %d", rec.Code)
	}
	rec := post(map[string]any{"name": "esxi01", "host": "192.168.1.50", "user": "root", "password": "geheim1", "proxy": "prx"})
	if rec.Code != 200 {
		t.Fatalf("anlegen: %d %s", rec.Code, rec.Body)
	}
	var created struct {
		ID    string `json:"id"`
		JobID int64  `json:"job_id"`
	}
	json.Unmarshal(rec.Body.Bytes(), &created)
	if rec := post(map[string]any{"name": "anders", "host": "192.168.1.50", "user": "root", "password": "x", "proxy": "prx"}); rec.Code != 400 {
		t.Fatalf("doppelt angelegt: %d", rec.Code)
	}
	var os, sealed string
	s.db.QueryRow(`SELECT os,COALESCE(remote_secret,'') FROM agents WHERE id=?`, created.ID).Scan(&os, &sealed)
	if os != "vmware" || sealed == "" || strings.Contains(sealed, "geheim") {
		t.Fatalf("Eintrag: %s %q", os, sealed)
	}

	// first the proxy only reads the certificate, without any secret
	job, err := s.dispatch("prx")
	if err != nil || job == nil || strings.Contains(string(job.Params), "geheim") || strings.Contains(string(job.Params), `"user"`) {
		t.Fatalf("%v %+v", err, job)
	}
	do(s, "POST", "/api/agent/jobs/"+itoa(job.ID)+"/result", jsonStr(proto.JobResult{Success: true, VMware: &proto.VMwareInfo{Thumbprint: "AB:12"}}),
		map[string]string{"Authorization": "Bearer agent:prx:x"})
	nr := httptest.NewRecorder()
	s.handleIdentityNotices(nr, httptest.NewRequest("GET", "/api/identity-notices", nil), admin)
	if !strings.Contains(nr.Body.String(), `"vmware_cert"`) || !strings.Contains(nr.Body.String(), `"ab12"`) {
		t.Fatalf("Hinweis fehlt: %s", nr.Body)
	}
	if c := confirmVMware(s, created.ID, "ff"); c != 409 {
		t.Fatalf("anderes Zertifikat bestätigt: %d", c)
	}
	if c := confirmVMware(s, created.ID, "ab12"); c != 200 {
		t.Fatalf("Bestätigung: %d", c)
	}
	job, err = s.dispatch("prx")
	if err != nil || job == nil || job.Type != proto.JobVMwareAttach {
		t.Fatalf("%v %+v", err, job)
	}
	var p proto.VMwareAttachParams
	json.Unmarshal(job.Params, &p)
	if p.AgentID != created.ID || p.Password != "geheim1" || p.Secret == "" || p.Host != "192.168.1.50" || p.Name != "esxi01" {
		t.Fatalf("ausgelieferter Auftrag: %s", job.Params)
	}
	var stored string
	s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, job.ID).Scan(&stored)
	if strings.Contains(stored, "geheim") || strings.Contains(stored, p.Secret) {
		t.Fatalf("Geheimnisse im gespeicherten Auftrag: %s", stored)
	}

	// the proxy reports the certificate; the host then polls as an agent
	res := jsonStr(proto.JobResult{Success: true, Message: "ok", VMware: &proto.VMwareInfo{About: "VMware ESXi 7.0.3", Thumbprint: "ab12"}})
	do(s, "POST", "/api/agent/jobs/"+itoa(job.ID)+"/result", res, map[string]string{"Authorization": "Bearer agent:prx:x"})
	info := jsonStr(proto.AgentInfo{Hostname: "esxi01", OS: "vmware", OSVersion: "VMware ESXi 7.0.3", Version: proto.Version})
	if r := do(s, "POST", "/api/agent/poll?wait=0", info, map[string]string{"Authorization": "Bearer agent:" + created.ID + ":" + p.Secret}); r.Code != 200 && r.Code != 204 {
		t.Fatalf("Host meldet sich nicht an: %d %s", r.Code, r.Body)
	}
	lr := httptest.NewRecorder()
	s.handleVMwareHosts(lr, httptest.NewRequest("GET", "/api/vmware", nil), admin)
	var hosts []vmwareHostRow
	json.Unmarshal(lr.Body.Bytes(), &hosts)
	if len(hosts) != 1 || hosts[0].Thumbprint != "ab12" || hosts[0].About != "VMware ESXi 7.0.3" || !hosts[0].Online || hosts[0].ProxyHost != "HV01" ||
		hosts[0].AttachStatus != "success" || strings.Contains(lr.Body.String(), "geheim") {
		t.Fatalf("Liste: %s", lr.Body)
	}

	// no agent update for the host itself
	if n := s.queueAgentUpdates("", "admin"); n != 0 {
		var cnt int
		s.db.QueryRow(`SELECT COUNT(*) FROM jobs WHERE agent_id=? AND type='update'`, created.ID).Scan(&cnt)
		if cnt != 0 {
			t.Fatal("Update für den VMware-Host eingeplant")
		}
	}

	// edit without password keeps it; a new address forgets the certificate
	b, _ := json.Marshal(map[string]any{"name": "esxi01", "host": "esxi01.lab", "user": "root", "proxy": "prx"})
	ur := httptest.NewRecorder()
	req := httptest.NewRequest("PUT", "/api/vmware/"+created.ID, bytes.NewReader(b))
	req.SetPathValue("id", created.ID)
	s.handleVMwareUpdate(ur, req, admin)
	if ur.Code != 200 {
		t.Fatalf("bearbeiten: %d %s", ur.Code, ur.Body)
	}
	job, _ = s.dispatch("prx")
	p = proto.VMwareAttachParams{}
	json.Unmarshal(job.Params, &p)
	if job.Type != proto.JobVMwareAttach || p.Password != "" || p.Host != "esxi01.lab" || p.Thumbprint != "" {
		t.Fatalf("nach Bearbeiten: %s", job.Params)
	}

	// removing it tells the proxy
	dr := httptest.NewRecorder()
	req = httptest.NewRequest("POST", "/api/agents/"+created.ID+"/uninstall", nil)
	req.SetPathValue("id", created.ID)
	s.handleAgentUninstall(dr, req, admin)
	var detach int
	s.db.QueryRow(`SELECT COUNT(*) FROM jobs WHERE agent_id='prx' AND type=? AND json_extract(params,'$.agent_id')=?`, proto.JobVMwareDetach, created.ID).Scan(&detach)
	var removed int64
	s.db.QueryRow(`SELECT removed FROM agents WHERE id=?`, created.ID).Scan(&removed)
	if detach != 1 || removed == 0 {
		t.Fatalf("entfernen: detach %d removed %d", detach, removed)
	}
}

func confirmVMware(s *Server, id, thumbprint string) int {
	rec := httptest.NewRecorder()
	req := httptest.NewRequest("POST", "/api/vmware/"+id+"/confirm", strings.NewReader(jsonStr(map[string]string{"thumbprint": thumbprint})))
	req.SetPathValue("id", id)
	s.handleVMwareConfirm(rec, req, &user{Name: "admin", Role: "admin"})
	return rec.Code
}
