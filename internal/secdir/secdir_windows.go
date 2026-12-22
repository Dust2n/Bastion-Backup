//go:build windows

// Package secdir creates folders for secrets that only the system and
// administrators can open.
package secdir

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// Owner Administrators, full access for SYSTEM and Administrators only,
// nothing inherited from the parent folder.
const sddl = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"

// Create makes a new folder with these rights; it must not exist yet.
func Create(dir string) error {
	sd, err := windows.SecurityDescriptorFromString(sddl)
	if err != nil {
		return err
	}
	sa := windows.SecurityAttributes{SecurityDescriptor: sd}
	sa.Length = uint32(unsafe.Sizeof(sa))
	name, err := windows.UTF16PtrFromString(dir)
	if err != nil {
		return err
	}
	if err := windows.CreateDirectory(name, &sa); err != nil {
		return &os.PathError{Op: "mkdir", Path: dir, Err: err}
	}
	return nil
}

// Ensure returns once dir exists and only the system and administrators
// have access. In places like C:\ProgramData any user can create the folder
// first and keep control of it as its owner: such a folder is moved aside.
func Ensure(dir string) error {
	if err := os.MkdirAll(filepath.Dir(dir), 0o700); err != nil {
		return err
	}
	st, err := os.Lstat(dir)
	if errors.Is(err, os.ErrNotExist) {
		return Create(dir)
	}
	if err != nil {
		return err
	}
	if !st.IsDir() || !trustedOwner(dir) {
		aside := fmt.Sprintf("%s.fremd-%s", dir, time.Now().Format("20060102-150405"))
		if err := os.Rename(dir, aside); err != nil {
			return fmt.Errorf("%s gehört einem anderen Benutzer und lässt sich nicht beiseitelegen: %w", dir, err)
		}
		return Create(dir)
	}
	return Protect(dir)
}

// Protect replaces the rights of an existing folder. Its content inherits
// the new ones.
func Protect(dir string) error {
	sd, err := windows.SecurityDescriptorFromString(sddl)
	if err != nil {
		return err
	}
	dacl, _, err := sd.DACL()
	if err != nil {
		return err
	}
	if !trustedOwner(dir) { // the owner could change the rights back
		admins, err := windows.CreateWellKnownSid(windows.WinBuiltinAdministratorsSid)
		if err != nil {
			return err
		}
		if err := windows.SetNamedSecurityInfo(dir, windows.SE_FILE_OBJECT, windows.OWNER_SECURITY_INFORMATION, admins, nil, nil, nil); err != nil {
			return err
		}
	}
	return windows.SetNamedSecurityInfo(dir, windows.SE_FILE_OBJECT,
		windows.DACL_SECURITY_INFORMATION|windows.PROTECTED_DACL_SECURITY_INFORMATION, nil, nil, dacl, nil)
}

// Secured reports whether dir belongs to the system or an administrator and
// has its own rights instead of inherited ones.
func Secured(dir string) bool {
	sd, err := windows.GetNamedSecurityInfo(dir, windows.SE_FILE_OBJECT, windows.DACL_SECURITY_INFORMATION)
	if err != nil {
		return false
	}
	c, _, err := sd.Control()
	return err == nil && c&windows.SE_DACL_PROTECTED != 0 && trustedOwner(dir)
}

func trustedOwner(dir string) bool {
	sd, err := windows.GetNamedSecurityInfo(dir, windows.SE_FILE_OBJECT, windows.OWNER_SECURITY_INFORMATION)
	if err != nil {
		return false
	}
	owner, _, err := sd.Owner()
	if err != nil || owner == nil {
		return false
	}
	if owner.IsWellKnown(windows.WinLocalSystemSid) || owner.IsWellKnown(windows.WinBuiltinAdministratorsSid) {
		return true
	}
	// the account running this program, e.g. an administrator without UAC
	u, err := windows.GetCurrentProcessToken().GetTokenUser()
	return err == nil && owner.Equals(u.User.Sid)
}
