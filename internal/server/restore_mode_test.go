package server

import (
	"encoding/json"
	"fmt"
	"testing"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

func TestRestoreModes(t *testing.T) {
	for _, mode := range []string{"test", "new", "replace", "failed", "reconnected", "canceled"} {
		t.Run(mode, func(t *testing.T) {
			s := testServer(t)
			exec := func(q string, args ...any) {
				t.Helper()
				if _, err := s.db.Exec(q, args...); err != nil {
					t.Fatal(err)
				}
			}
			exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,last_seen,machine_id) VALUES('orig','PC1','windows','amd64',?,?,?,'aaaa')`, sha("original"), now(), now())
			exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled) VALUES('host','hv01','windows','amd64',?,?)`, sha("h"), now())
			snap := &repo.Snapshot{ID: "img", AgentID: "orig", Hostname: "PC1", Kind: "image", OS: "windows"}
			exec("INSERT INTO snapshots(id,agent_id,data) VALUES('img','orig',?)", jsonStr(snap))
			for _, bad := range []string{"replace", "unknown", "test"} {
				if err := s.validateRestoreMode(snap, bad, "LAN", false); err == nil {
					t.Fatal("unsafe mode", bad)
				}
			}
			if s.validateRestoreMode(snap, "new", "", true) == nil {
				t.Fatal("duplicate MAC accepted")
			}
			exec("UPDATE agents SET last_seen=? WHERE id='orig'", now()-3600)
			intent := mode
			if mode == "failed" || mode == "reconnected" || mode == "canceled" {
				intent = "replace"
			}
			if err := s.validateRestoreMode(snap, intent, "", false); err != nil {
				t.Fatal(err)
			}
			exec(`INSERT INTO jobs(id,agent_id,type,status,params,created,started,updated) VALUES(91,'host','restore_vm','running',?,?,?,?)`, jsonStr(proto.RestoreVMParams{RestoreMode: intent, SnapshotID: "img"}), now(), now(), now())
			exec(`INSERT INTO restore_tokens(hash,job_id,snapshot_id,agent_id,expires) VALUES(?,91,'img','host',?)`, sha("ticket"), now()+3600)
			exec("INSERT INTO vm_guest(job_id) VALUES(91)")
			guest := map[string]string{"Authorization": "Bearer restore:ticket"}
			base := "/api/agent/jobs/91/"
			w := do(s, "POST", base+"identity", "{}", guest)
			var id proto.IdentityParams
			if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &id) != nil {
				t.Fatalf("identity: %d %s", w.Code, w.Body)
			}
			if err := s.checkGuestMode(91); err != nil {
				t.Fatal(err)
			}
			if mode == "test" {
				if id.AgentID != "" || id.Secret != "" {
					t.Fatal("test received an identity")
				}
				return
			}
			if id.Secret == "" {
				t.Fatal("no credential")
			}
			if mode == "new" {
				if id.AgentID == "" || id.AgentID == "orig" || id.CloneOf != "orig" {
					t.Fatal("no separate ID")
				}
				return
			}
			if id.AgentID != "orig" {
				t.Fatal("wrong ID")
			}
			info := agentInfo("bbbb", precision)
			info.Restored = &proto.RestoredMarker{JobID: 91, SnapshotID: "img"}
			auth := "agent:orig:" + id.Secret
			if code, _ := poll(t, s, auth, info); code != 401 {
				t.Fatal("activated before completion")
			}
			if mode == "reconnected" {
				exec("UPDATE agents SET last_seen=? WHERE id='orig'", now()-1000)
				if s.checkGuestMode(91) == nil {
					t.Fatal("reconnection ignored")
				}
			}
			if mode == "canceled" {
				exec("UPDATE jobs SET cancel=1 WHERE id=91")
			}
			do(s, "POST", base+"result", `{"success":true}`, guest)
			do(s, "POST", base+"result", fmt.Sprintf(`{"success":%t}`, mode != "failed"), map[string]string{"Authorization": "Bearer agent:host:h"})
			code, _ := poll(t, s, auth, info)
			if mode == "replace" {
				if code >= 300 {
					t.Fatalf("activation: %d", code)
				}
				if code, _ := poll(t, s, "agent:orig:original", info); code != 401 {
					t.Fatal("old credential still accepted")
				}
			} else if code != 401 {
				t.Fatal("unsafe transfer")
			}
			var hash string
			s.db.QueryRow("SELECT secret_hash FROM agents WHERE id='orig'").Scan(&hash)
			if mode != "replace" && hash != sha("original") {
				t.Fatal("lost original")
			}
		})
	}
}
