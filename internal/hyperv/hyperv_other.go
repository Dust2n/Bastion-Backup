//go:build !windows

package hyperv

// New returns nil: Hyper-V only exists on Windows.
func New(stateDir string) Host { return nil }
