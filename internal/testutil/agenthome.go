// Package testutil provides fixtures shared by the agent and server tests.
package testutil

import (
	"os/exec"
	"os/user"
	"runtime"
	"testing"
)

// AgentHome keeps all agent state, including credentials, in a fresh test directory.
func AgentHome(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	if runtime.GOOS == "windows" {
		// SaveConfig removes inherited permissions for the service directory.
		// A non-elevated test runner needs its own explicit entry on this fixture
		// to continue writing marker files and to clean up after the test.
		current, err := user.Current()
		if err != nil {
			t.Fatal(err)
		}
		cmd := exec.Command("icacls", dir, "/grant:r", "*"+current.Uid+":(OI)(CI)F", "/Q")
		if output, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("temporary agent directory: %v: %s", err, output)
		}
	}
	t.Setenv("BASTION_HOME", dir)
	return dir
}
