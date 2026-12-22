package server

import (
	"encoding/json"
	"fmt"
	"strings"
	"time"

	"bastion/internal/proto"
)

// jobTitle says in a few words what a job does ("ERP01 als VM ERP01-Test
// wiederherstellen"). It is empty where the name of the job type says it all.
func (s *Server) jobTitle(typ, agentID, params string) string {
	var p struct {
		SnapshotID  string   `json:"snapshot_id"`
		Volume      string   `json:"volume"`
		Name        string   `json:"name"`
		RestoreMode string   `json:"restore_mode"`
		Paths       []string `json:"paths"`
		Archive     string   `json:"archive"`
		Path        string   `json:"path"`
		AgentID     string   `json:"agent_id"`
		VM          string   `json:"vm"`
		Version     string   `json:"version"`
		To          int64    `json:"to"`
	}
	if params == "" || json.Unmarshal([]byte(params), &p) != nil {
		return ""
	}
	var owner, host string // of the backup
	var at int64
	if p.SnapshotID != "" {
		s.db.QueryRow(`SELECT s.agent_id,COALESCE(a.hostname,''),s.time FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id WHERE s.id=?`, p.SnapshotID).Scan(&owner, &host, &at)
	}
	what := host
	if p.Volume != "" && p.VM != proto.ImageTest {
		what = "VM " + p.Volume
	}
	stand := ""
	if at > 0 {
		stand = " vom " + time.Unix(at, 0).Format("02.01. 15:04")
	}
	switch typ {
	case proto.JobRestoreVM:
		switch {
		case what == "":
			return ""
		case p.RestoreMode == "replace":
			return what + " durch Stand" + stand + " ersetzen"
		case p.Name == "" || p.Name == p.Volume:
			return what + " wiederherstellen"
		case p.Volume != "":
			return short(what) + " als " + short(p.Name) + " wiederherstellen"
		}
		return short(what) + " als VM " + short(p.Name) + " wiederherstellen"
	case proto.JobRestoreImage:
		if p.Volume == "" {
			what = "System"
			if owner != agentID && host != "" {
				what += " von " + host
			}
		}
		return what + stand + " wiederherstellen"
	case proto.JobRestoreFiles:
		switch len(p.Paths) {
		case 0:
			return strings.TrimSpace(p.Volume+" komplett") + " wiederherstellen"
		case 1:
			return short(lastPart(p.Paths[0])) + " wiederherstellen"
		}
		return fmt.Sprintf("%d Dateien und Ordner wiederherstellen", len(p.Paths))
	case proto.JobBootTest:
		if what != "" {
			return "Starttest " + what
		}
	case proto.JobImport:
		if p.Archive != "" {
			return "Import " + short(lastPart(p.Archive))
		}
	case proto.JobAcronisScan:
		if p.Path != "" {
			return short(p.Path) + " durchsuchen"
		}
	case proto.JobUpdate:
		if p.Version != "" {
			return "Agent-Update auf " + p.Version
		}
	case proto.JobVMwareAttach, proto.JobVMwareDetach:
		var name string
		s.db.QueryRow(`SELECT hostname FROM agents WHERE id=?`, p.AgentID).Scan(&name)
		if name != "" && typ == proto.JobVMwareAttach {
			return "VMware-Host " + name + " verbinden"
		} else if name != "" {
			return "VMware-Host " + name + " trennen"
		}
	case jobExportFile:
		if what != "" {
			return what + stand + " exportieren"
		}
	case jobImportFile:
		return "Import " + short(p.Name)
	case jobStorageMove:
		var name string
		s.db.QueryRow(`SELECT name FROM storages WHERE id=?`, p.To).Scan(&name)
		if name != "" {
			return "Backups nach " + name + " verschieben"
		}
	}
	return ""
}

func lastPart(path string) string {
	path = strings.TrimRight(path, `/\`)
	return path[strings.LastIndexAny(path, `/\`)+1:]
}

func short(name string) string {
	if r := []rune(name); len(r) > 32 {
		return string(r[:31]) + "…"
	}
	return name
}
