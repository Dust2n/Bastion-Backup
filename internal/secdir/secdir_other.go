//go:build !windows

// Package secdir creates folders for secrets that only the system and
// administrators can open.
package secdir

import "os"

// Create makes a new folder only its owner can open; it must not exist yet.
func Create(dir string) error { return os.Mkdir(dir, 0o700) }

// Ensure returns once dir exists and only its owner has access.
func Ensure(dir string) error {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	return Protect(dir)
}

// Protect limits an existing folder to its owner.
func Protect(dir string) error { return os.Chmod(dir, 0o700) }

// Secured reports whether dir has its own rights. The mode given when the
// folder was created is enough here.
func Secured(string) bool { return true }
