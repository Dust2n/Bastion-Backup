package agent

import (
	"encoding/json"
	"io"
	"log"
	"os"
	"testing"

	"bastion/internal/proto"
	"bastion/internal/testutil"
)

func TestAdoptIdentityAndRestoreNote(t *testing.T) {
	testutil.AgentHome(t)
	cfg := &Config{Server: "https://backup:8443", AgentID: "orig", Secret: "alt"}
	if err := SaveConfig(cfg); err != nil {
		t.Fatal(err)
	}
	a := New(cfg, log.New(io.Discard, "", 0))
	if readRestoredMarker() != nil {
		t.Fatal("Hinweis ohne Datei")
	}
	if err := os.WriteFile(restoredMarkerPath(), []byte(`{"job_id":17,"snapshot_id":"img"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if m := readRestoredMarker(); m == nil || m.JobID != 17 {
		t.Fatalf("Hinweis: %+v", m)
	}
	params, _ := json.Marshal(proto.IdentityParams{AgentID: "klon", Secret: "neu", CloneOf: "orig", Reason: "Test"})
	a.adoptIdentity(proto.Job{Type: proto.JobIdentity, Params: params})
	saved, err := LoadConfig()
	if err != nil || saved.AgentID != "klon" || saved.Secret != "neu" || saved.Server != cfg.Server || a.cfg.AgentID != "klon" {
		t.Fatalf("gespeichert: %+v %v / im Speicher %+v", saved, err, a.cfg)
	}
	a.adoptIdentity(proto.Job{Type: proto.JobIdentity, Params: []byte(`{"agent_id":""}`)})
	if a.cfg.AgentID != "klon" {
		t.Error("unvollständige Identität übernommen")
	}
}
