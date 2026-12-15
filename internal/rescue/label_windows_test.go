//go:build windows

package rescue

import "testing"

func TestLabelArg(t *testing.T) {
	if got := labelArg(""); got != "" {
		t.Errorf("labelArg(\"\") = %q, diskpart lehnt label=\"\" ab", got)
	}
	if got := labelArg("Daten"); got != ` label="Daten"` {
		t.Errorf("labelArg(Daten) = %q", got)
	}
}
