package server

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestWindowsSingleUseCommand(t *testing.T) {
	s := testServer(t)
	s.setSetting("public_url", "https://backup.test:8443")
	dir := s.path("agents", "windows-amd64")
	if err := os.MkdirAll(dir, 0700); err != nil {
		t.Fatal(err)
	}
	data := []byte("test agent")
	if err := os.WriteFile(filepath.Join(dir, "bastion-agent.exe"), data, 0600); err != nil {
		t.Fatal(err)
	}
	s.scanAgentBinaries()
	t.Cleanup(func() { binMu.Lock(); binaries = map[string]agentBinary{}; binMu.Unlock() })
	w := httptest.NewRecorder()
	req := httptest.NewRequest("POST", "/api/tokens", strings.NewReader(`{"label":"PowerShell","uses":1,"days":1,"plan_id":0,"group":"Büro"}`))
	s.handleTokenCreate(w, req, &user{Name: "test"})
	var result struct {
		Token, Hash string
		Commands    map[string]string
	}
	if err := json.Unmarshal(w.Body.Bytes(), &result); err != nil {
		t.Fatal(err)
	}
	if result.Token == "" || result.Hash != sha(result.Token) {
		t.Fatal("missing token or hash")
	}
	line := result.Commands["windows_download"]
	for _, part := range []string{"--pinnedpubkey 'sha256//" + s.keyPin() + "'", "https://backup.test:8443/dl/agents/windows-amd64/bastion-agent.exe", "--fingerprint '" + s.fp + "'", "--token '" + result.Token + "'", fmt.Sprintf("%x", sha256.Sum256(data)), "Get-FileHash", "finally"} {
		if !strings.Contains(line, part) {
			t.Errorf("missing %s", part)
		}
	}
	if strings.ContainsAny(line, "\r\n") || strings.Contains(line, "ExecutionPolicy") || strings.Index(line, "Get-FileHash") > strings.Index(line, "& $exe install") {
		t.Fatal("expected a direct, verified PowerShell one-liner")
	}
	var expiry int64
	if err := s.db.QueryRow("SELECT expires-created FROM tokens WHERE hash=?", result.Hash).Scan(&expiry); err != nil || expiry != 86400 {
		t.Fatalf("expiry %d %v", expiry, err)
	}
	agent, status := enroll(t, s, result.Token, "PC01", nil)
	if status != 200 {
		t.Fatal(status)
	}
	var grp string
	if err := s.db.QueryRow("SELECT grp FROM agents WHERE id=?", agent.AgentID).Scan(&grp); err != nil || grp != "Büro" {
		t.Fatalf("group %s: %v", grp, err)
	}
	if _, status = enroll(t, s, result.Token, "PC02", nil); status != 403 {
		t.Fatalf("reused token: %d", status)
	}
	s.setSetting("public_url", "http://backup.test")
	if s.installCommands("unused")["windows_download"] != "" {
		t.Fatal("offered PowerShell command without TLS")
	}
}
