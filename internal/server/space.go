package server

import (
	"encoding/json"
	"fmt"
	"time"

	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

// A storage keeps a reserve free: a backup stops with a clear message
// before the disk is full, so the server, its database and other data on
// the same disk keep working.
const minReserve = 5 * layout.GiB

// storeFree is diskFree; tests replace it.
var storeFree = diskFree

// reserveFor returns the space a storage of the given size keeps free:
// 2 %, at least 5 GiB.
func reserveFor(total int64) int64 {
	return max(minReserve, total/50)
}

// storeSpace reports free and reserved space of a store. ok is false when
// the size cannot be determined (then nothing is enforced).
func storeSpace(st *repo.Store) (free, reserve int64, ok bool) {
	free, total := storeFree(st.Dir())
	if total <= 0 {
		return 0, 0, false
	}
	return free, reserveFor(total), true
}

func errStorageFull(free, reserve int64) error {
	return fmt.Errorf("Speicherort fast voll: noch %s frei, %s bleiben als Reserve frei. Speicherort vergrößern, alte Backups löschen oder Laufwerke im Plan abwählen",
		layout.Human(free), layout.Human(reserve))
}

// imageEstimate is the data an image backup of the agent reads: the used
// space of the volumes in its last reported layout, without the volumes
// the backup leaves out. 0 when unknown.
func (s *Server) imageEstimate(agentID string, skip []string) int64 {
	var stored string
	if s.db.QueryRow(`SELECT COALESCE(layout,'') FROM agents WHERE id=?`, agentID).Scan(&stored) != nil || stored == "" {
		return 0
	}
	var m layout.Machine
	if json.Unmarshal([]byte(stored), &m) != nil {
		return 0
	}
	m.SkipVolumes(skip)
	var used int64
	for _, v := range m.Volumes() {
		used += v.Used
	}
	return used
}

// checkSpace runs before a backup job starts. It fails the job when the
// storage is already at its reserve, or when even at a compression of 2:1
// the first full image could not fit. When the space is merely tight it
// returns a warning for the job log.
func (s *Server) checkSpace(st *repo.Store, agentID string, bp *proto.BackupParams) (warn string, err error) {
	free, reserve, ok := storeSpace(st)
	if !ok {
		return "", nil
	}
	if free <= reserve {
		return "", errStorageFull(free, reserve)
	}
	if bp.Kind != "image" || bp.Parent != "" {
		return "", nil // incremental: only the changes are new
	}
	need := s.imageEstimate(agentID, bp.SkipVolumes)
	room := free - reserve
	switch {
	case need == 0 || room >= need:
		return "", nil
	case room < need/2:
		return "", fmt.Errorf("Zu wenig Platz für das erste Image: belegt sind %s, am Speicherort sind nur %s nutzbar (%s frei, %s Reserve). Speicherort vergrößern oder Laufwerke im Plan abwählen",
			layout.Human(need), layout.Human(room), layout.Human(free), layout.Human(reserve))
	default:
		return fmt.Sprintf("%s Platz knapp: belegt sind %s, nutzbar %s. Reicht die Kompression nicht, bricht das Backup an der Reserve von %s ab",
			time.Now().Format("15:04:05"), layout.Human(need), layout.Human(room), layout.Human(reserve)), nil
	}
}
