package server

import (
	"fmt"
	"net/http"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

// Network is the final guest network. The temporary rescue network may
// still be required to read an image before the guest OS is started.
func (s *Server) validateRestoreMode(snap *repo.Snapshot, mode, network string, keepMAC bool) error {
	switch mode {
	case "": // Clients predating the mode selector.
		return nil
	case "test":
		if network != "" || keepMAC {
			return fmt.Errorf("Test nur ohne Netzwerk und ohne Original-MAC")
		}
	case "new":
		if keepMAC {
			return fmt.Errorf("Neue Maschine benötigt neue MAC-Adressen")
		}
		if network != "" && (snap.Kind != "image" || snap.Imported != "") {
			return fmt.Errorf("Kopie vor dem Verbinden im Gast einrichten")
		}
	case "replace":
		// A host-level VM backup contains the guest's own configuration.
		// Its snapshot agent belongs to the hypervisor, never to the guest.
		if snap.Kind == "image" {
			if snap.Imported != "" {
				return fmt.Errorf("Import ohne übertragbare Agent-ID")
			}
			var seen int64
			if err := s.db.QueryRow(`SELECT last_seen FROM agents WHERE id=? AND removed=0 AND imported=0 AND secret_hash<>'' AND proxy=''`, snap.AgentID).Scan(&seen); err != nil {
				return fmt.Errorf("Kein aktiver Agenteneintrag für das Original")
			}
			if now()-seen < cloneWindow {
				return fmt.Errorf("Original ausschalten und 10 Minuten ohne Agent-Kontakt abwarten")
			}
		}
	default:
		return fmt.Errorf("Unbekannter Wiederherstellungsmodus")
	}
	return nil
}

// Issue a different secret to the restored system. The original continues
// to authenticate until the new guest actually polls after job success.
func (s *Server) stageReplacement(w http.ResponseWriter, job int64, snap *repo.Snapshot) {
	machineMu.Lock()
	defer machineMu.Unlock()
	if snap.Kind != "image" || s.validateRestoreMode(snap, "replace", "", false) != nil {
		httpErr(w, 409, "Original nicht für die Übernahme verfügbar")
		return
	}
	secret := randToken(32)
	result, err := s.db.Exec(`INSERT INTO replacement_agents(agent_id,job_id,previous_hash,next_hash,seen,expires)
 SELECT a.id,j.id,a.secret_hash,?,a.last_seen,? FROM agents a JOIN jobs j ON j.id=?
 WHERE a.id=? AND a.removed=0 AND a.last_seen<=? AND j.type='restore_vm' AND j.cancel=0 AND j.status='running'
 AND json_extract(j.params,'$.snapshot_id')=? AND json_extract(j.params,'$.restore_mode')='replace'
 ON CONFLICT(agent_id) DO UPDATE SET job_id=excluded.job_id,previous_hash=excluded.previous_hash,
 next_hash=excluded.next_hash,seen=excluded.seen,expires=excluded.expires
 WHERE replacement_agents.job_id=excluded.job_id OR replacement_agents.expires<=?
 OR NOT EXISTS (SELECT 1 FROM jobs WHERE id=replacement_agents.job_id AND status IN ('running','success') AND cancel=0)`,
		sha(secret), now()+7*86400, job, snap.AgentID, now()-cloneWindow, snap.ID, now())
	if err != nil {
		httpErr(w, 500, "Übernahme konnte nicht vorbereitet werden")
		return
	}
	if n, _ := result.RowsAffected(); n != 1 {
		httpErr(w, 409, "Übernahme nicht verfügbar")
		return
	}
	writeJSON(w, proto.IdentityParams{AgentID: snap.AgentID, Secret: secret})
}

// The host must not start a managed image without a prepared identity.
func (s *Server) checkGuestMode(job int64) error {
	var mode, imported string
	if err := s.db.QueryRow(`SELECT COALESCE(json_extract(j.params,'$.restore_mode'),''),COALESCE(json_extract(s.data,'$.imported'),'')
 FROM jobs j LEFT JOIN snapshots s ON s.id=json_extract(j.params,'$.snapshot_id') WHERE j.id=?`, job).Scan(&mode, &imported); err != nil {
		return fmt.Errorf("Wiederherstellungsmodus nicht lesbar")
	}
	var ok int
	switch mode {
	case "replace":
		s.db.QueryRow(`SELECT 1 FROM replacement_agents r JOIN agents a ON a.id=r.agent_id WHERE r.job_id=? AND r.expires>? AND a.removed=0 AND a.secret_hash=r.previous_hash AND a.last_seen=r.seen`, job, now()).Scan(&ok)
	case "new":
		if imported != "" {
			return nil
		}
		s.db.QueryRow(`SELECT 1 FROM agents WHERE restore_job=? AND removed=0`, job).Scan(&ok)
	default:
		return nil
	}
	if ok != 1 {
		return fmt.Errorf("Agent-ID nicht vorbereitet. Originalstatus, Agent im Backup und Rettungsmedium prüfen")
	}
	return nil
}

// Only the first poll can consume the pending credential. Any contact
// from the original after staging invalidates the handover.
func (s *Server) activateReplacement(id, hash string) bool {
	machineMu.Lock()
	defer machineMu.Unlock()
	tx, err := s.db.Begin()
	if err != nil {
		return false
	}
	defer tx.Rollback()
	result, err := tx.Exec(`UPDATE agents SET secret_hash=?,machine_id='',macs='[]',clone_seen=0
 WHERE id=? AND removed=0 AND imported=0 AND proxy='' AND last_seen<=?
 AND EXISTS (SELECT 1 FROM replacement_agents r JOIN jobs j ON j.id=r.job_id
 WHERE r.agent_id=agents.id AND r.previous_hash=agents.secret_hash AND r.next_hash=? AND r.seen=agents.last_seen
 AND r.expires>? AND j.type='restore_vm' AND j.status='success' AND j.cancel=0 AND json_extract(j.params,'$.restore_mode')='replace')`,
		hash, id, now()-cloneWindow, hash, now())
	if err != nil {
		return false
	}
	if n, _ := result.RowsAffected(); n != 1 {
		return false
	}
	if _, err = tx.Exec("DELETE FROM replacement_agents WHERE agent_id=?", id); err != nil {
		return false
	}
	if tx.Commit() != nil {
		return false
	}
	s.audit("-", "agent_replaced", "Agent-ID übernommen: "+id)
	return true
}
