// Package bastion holds the manual, so that the server can show it without
// an internet connection and always in the version it belongs to.
package bastion

import "embed"

// Manual contains wiki.md and the guides it links to. ManualGuides lists
// the latter in the order in which they follow the manual.
//
//go:embed wiki.md docs/WIEDERHERSTELLUNG.md docs/HYPERV-CLUSTER.md docs/PROXMOX.md docs/VMWARE.md
var Manual embed.FS

var ManualGuides = []string{"WIEDERHERSTELLUNG", "HYPERV-CLUSTER", "PROXMOX", "VMWARE"}
