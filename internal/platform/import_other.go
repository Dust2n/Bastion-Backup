//go:build !windows

package platform

import (
	"context"
	"fmt"
)

// AttachImages is only available on Windows (VHDX images of Windows
// machines).
func AttachImages(files []string) (*Imported, error) {
	return nil, fmt.Errorf("der Import von VHDX-Images ist nur mit einem Windows-Agent möglich")
}

// MountAcronis needs the Acronis agent for Windows.
func MountAcronis(a AcronisArchive) (*Imported, error) {
	return nil, fmt.Errorf("der Import von Acronis-Archiven ist nur mit einem Windows-Agent möglich")
}

// ScanAcronis needs the Acronis agent for Windows.
func ScanAcronis(ctx context.Context, root AcronisArchive, logf func(string, ...any)) (*AcronisCatalog, error) {
	return nil, fmt.Errorf("Acronis-Archive lassen sich nur mit einem Windows-Agent durchsuchen")
}
