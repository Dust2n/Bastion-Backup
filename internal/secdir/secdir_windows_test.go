//go:build windows

package secdir

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"golang.org/x/sys/windows"

	"bastion/internal/fsx"
)

func rights(t *testing.T, p string) string {
	sd, err := windows.GetNamedSecurityInfo(p, windows.SE_FILE_OBJECT, windows.DACL_SECURITY_INFORMATION|windows.OWNER_SECURITY_INFORMATION)
	if err != nil {
		t.Fatal(err)
	}
	return sd.String()
}

func TestEnsure(t *testing.T) {
	base := t.TempDir()
	dir := filepath.Join(base, "neu")
	if err := Ensure(dir); err != nil {
		t.Fatal(err)
	}
	if r := rights(t, dir); !strings.Contains(r, "D:P") || strings.Count(r, "(A;") != 2 {
		t.Errorf("neuer Ordner: %s", r)
	}
	// a folder that Users may read, owned by an administrator
	old := filepath.Join(base, "alt")
	os.Mkdir(old, 0o700)
	os.WriteFile(filepath.Join(old, "agent.json"), []byte("x"), 0o600)
	sd, _ := windows.SecurityDescriptorFromString("D:(A;OICI;FA;;;WD)")
	dacl, _, _ := sd.DACL()
	windows.SetNamedSecurityInfo(old, windows.SE_FILE_OBJECT, windows.DACL_SECURITY_INFORMATION, nil, nil, dacl, nil)
	if err := Ensure(old); err != nil {
		t.Fatal(err)
	}
	if r := rights(t, filepath.Join(old, "agent.json")); strings.Contains(r, ";WD)") || strings.Contains(r, ";BU)") {
		t.Errorf("Inhalt weiter für alle offen: %s", r)
	}
	// planted by a normal user (owner Guests stands in for one)
	planted := filepath.Join(base, "fremd")
	os.Mkdir(planted, 0o700)
	os.WriteFile(filepath.Join(planted, "agent.json"), []byte("boese"), 0o600)
	fsx.EnablePrivileges() // setting a foreign owner needs SeRestorePrivilege
	guests, _ := windows.CreateWellKnownSid(windows.WinBuiltinGuestsSid)
	if err := windows.SetNamedSecurityInfo(planted, windows.SE_FILE_OBJECT, windows.OWNER_SECURITY_INFORMATION, guests, nil, nil, nil); err != nil {
		t.Skipf("Besitzer nicht setzbar: %v", err)
	}
	if err := Ensure(planted); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(planted, "agent.json")); err == nil {
		t.Error("Inhalt des fremden Ordners übernommen")
	}
}
