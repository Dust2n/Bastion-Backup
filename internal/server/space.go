package server

import (
	"fmt"
	"net/http"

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

// checkReserve runs before a backup job is handed to the agent: a
// storage already at its reserve takes no backup.
func checkReserve(st *repo.Store) error {
	if free, reserve, ok := storeSpace(st); ok && free <= reserve {
		return errStorageFull(free, reserve)
	}
	return nil
}

// spaceVerdict judges a backup that reads need bytes. Only a full backup
// (no previous one) is estimated: an incremental one adds only changes.
// It fails when even at a compression of 2:1 the data could not fit and
// warns when the space is merely tight.
func spaceVerdict(free, reserve, need int64, full bool) proto.SpaceReply {
	if free <= reserve {
		return proto.SpaceReply{Error: errStorageFull(free, reserve).Error()}
	}
	room := free - reserve
	if !full || need <= room {
		return proto.SpaceReply{}
	}
	if room < need/2 {
		return proto.SpaceReply{Error: fmt.Sprintf("Zu wenig Platz für das erste Backup: zu sichern sind %s, am Speicherort sind nur %s nutzbar (%s frei, %s Reserve). Speicherort vergrößern oder Laufwerke im Plan abwählen",
			layout.Human(need), layout.Human(room), layout.Human(free), layout.Human(reserve))}
	}
	return proto.SpaceReply{Warning: fmt.Sprintf("Platz knapp: zu sichern sind %s, nutzbar %s. Reicht die Kompression nicht, bricht das Backup an der Reserve von %s ab",
		layout.Human(need), layout.Human(room), layout.Human(reserve))}
}

// handleSpace answers the agent's check right before a backup reads data.
func (s *Server) handleSpace(w http.ResponseWriter, r *http.Request, p *principal) {
	_, status, _, err := s.jobFor(r, p)
	if err != nil {
		httpErr(w, 403, "%v", err)
		return
	}
	var req proto.SpaceRequest
	if err := readJSON(r, &req); err != nil || req.Need < 0 || status != "running" {
		httpErr(w, 400, "ungültige Anfrage")
		return
	}
	st, _, err := s.storeFor(p)
	if err != nil {
		httpErr(w, 503, "Speicherort nicht verfügbar: %v", err)
		return
	}
	free, reserve, ok := storeSpace(st)
	if !ok {
		writeJSON(w, proto.SpaceReply{})
		return
	}
	writeJSON(w, spaceVerdict(free, reserve, req.Need, req.Full))
}
