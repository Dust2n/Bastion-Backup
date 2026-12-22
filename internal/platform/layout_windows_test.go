package platform

import (
	"encoding/json"
	"testing"
)

// Nodes of a failover cluster also list clustered disks that are not
// attached to them. These have no disk number.
func TestLayoutScriptSkipsDisksWithoutNumber(t *testing.T) {
	out, err := PowerShell(`
function Get-Disk {
  [pscustomobject]@{Number=[uint32]0; Size=100; PartitionStyle='GPT'; FriendlyName='System'; SerialNumber='1'; IsSystem=$true; IsBoot=$true; BusType='SAS'; OperationalStatus='Online'}
  [pscustomobject]@{Number=$null; Size=50; PartitionStyle='GPT'; FriendlyName='ClusterPerformanceHistory'; SerialNumber='2'; IsSystem=$false; IsBoot=$false; BusType='Spaces'; OperationalStatus='Online'}
}
function Get-Partition { [CmdletBinding()] param([Parameter(Mandatory)][uint32]$DiskNumber) }
` + layoutScript)
	if err != nil {
		t.Fatal(err)
	}
	var disks []psDisk
	if err := json.Unmarshal([]byte(out), &disks); err != nil {
		t.Fatalf("%v: %s", err, out)
	}
	if len(disks) != 1 || disks[0].Number != 0 || !disks[0].System {
		t.Errorf("Datenträger: %+v", disks)
	}
}
