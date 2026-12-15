package server

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"

	"bastion/internal/proto"
)

type retryInfo struct {
	parent, due int64
	attempt     int
}

func (s *Server) handleJobRetry(w http.ResponseWriter, r *http.Request, u *user) {
	id, err := s.retryBackup(pathID(r), u.Name, false)
	if err != nil {
		httpErr(w, 409, "%v", err)
		return
	}
	writeJSON(w, map[string]int64{"job_id": id})
}

func connectionFailure(message string) bool {
	m := strings.ToLower(message)
	for _, part := range []string{"connection reset", "connection refused", "connection timed out", "i/o timeout", "network is unreachable", "no route to host", "broken pipe", "tls handshake timeout", "verbindung unterbrochen", "verbindungsabbruch", "verbindung wurde getrennt", "verbindung zum server verloren", "connection aborted", "forcibly closed", "unexpected eof"} {
		if strings.Contains(m, part) {
			return true
		}
	}
	return false
}

// A retry is a new, cancellable queue entry. The original log is immutable.
// Serialise with normal enqueue so a simultaneous schedule or double-click
// cannot create a second backup for the same target.
func (s *Server) retryBackup(id int64, by string, auto bool) (int64, error) {
	s.enqueueMu.Lock()
	defer s.enqueueMu.Unlock()
	var agent, params, grp string
	var planID int64
	var attempts int
	err := s.db.QueryRow(`SELECT j.agent_id,j.plan_id,j.params,j.retry_attempt,a.grp FROM jobs j JOIN agents a ON j.agent_id=a.id
 WHERE j.id=? AND j.type='backup' AND j.status='failed' AND j.cancel=0 AND a.removed=0
 AND j.snapshot_id='' AND NOT EXISTS(SELECT 1 FROM snapshots WHERE job_id=j.id)
 AND NOT EXISTS(SELECT 1 FROM jobs WHERE retry_of=j.id)`, id).Scan(&agent, &planID, &params, &attempts, &grp)
	if err != nil {
		return 0, errors.New("Nur fehlgeschlagene Backups ohne gespeicherten Snapshot und ohne Folgeauftrag können wiederholt werden. Prüfe auch die Maschine.")
	}
	var bp proto.BackupParams
	if json.Unmarshal([]byte(params), &bp) != nil || (bp.Kind != "image" && bp.Kind != "files" && bp.Kind != proto.KindVM) {
		return 0, errors.New("Backup-Typ fehlt oder ist ungültig")
	}
	if err := s.checkRetryPlan(planID, agent, grp, bp.Kind, auto); err != nil {
		return 0, err
	}
	// Resolve the current parent, exclusions and plan settings at dispatch.
	bp.Parent = ""
	bp.ExcludePaths = nil
	bp.PlanID = planID
	retry := retryInfo{parent: id}
	if auto {
		limit := s.settingInt("backup_retries", 1)
		if attempts >= limit || attempts >= 3 {
			return 0, nil
		}
		retry.attempt = attempts + 1
		retry.due = now() + int64(300*retry.attempt)
	}
	child, err := s.enqueueLocked(agent, planID, proto.JobBackup, bp, by, retry)
	if err == nil {
		s.audit(by, "backup_retry", fmt.Sprintf("%d → %d", id, child))
		s.publishJob(id)
	}
	return child, err
}

func (s *Server) retryAfterDisconnect(id int64) {
	if _, err := s.retryBackup(id, "Automatik", true); err != nil {
		s.log.Printf("Auftrag %d: keine automatische Wiederholung: %v", id, err)
	}
}

// An agent polling again without its job has restarted. Rescue environments
// run independently and are handled by closeStalledImageRestores.
func (s *Server) closeForgottenJobs(agent string, running int64) {
	rows, err := s.db.Query(`UPDATE jobs SET status=CASE WHEN cancel=1 THEN 'canceled' ELSE 'failed' END,
 message='Agent wurde während des Auftrags neu gestartet',finished=?
 WHERE agent_id=? AND status='running' AND id<>? AND type<>'restore_image' AND COALESCE(created_by,'')<>? RETURNING id,type,status`, now(), agent, running, cloneUpdater)
	if err != nil {
		return
	}
	type result struct {
		id          int64
		typ, status string
	}
	var closed []result
	for rows.Next() {
		var j result
		if rows.Scan(&j.id, &j.typ, &j.status) == nil {
			closed = append(closed, j)
		}
	}
	rows.Close()
	for _, j := range closed {
		forgetSpeed(j.id)
		if j.typ == proto.JobBackup && j.status == "failed" {
			s.retryAfterDisconnect(j.id)
		}
		s.publishJob(j.id)
	}
}

func (s *Server) checkRetryPlan(planID int64, agent, grp, kind string, auto bool) error {
	if planID != 0 {
		p, err := s.getPlan(planID)
		if err != nil {
			return errors.New("Der Backup-Plan ist nicht mehr verfügbar")
		}
		if auto && !p.Enabled {
			return errors.New("Plan deaktiviert")
		}
		x := p.selection()
		guest := kind == proto.KindVM && p.Kind == "image" && len(x.guests[agent]) > 0
		if !guest && (p.Kind != kind || !x.includes(agent, grp)) {
			return errors.New("Typ oder Maschinenzuordnung des Plans hat sich geändert")
		}
	}
	return nil
}

// An agent can reconnect hours after the retry was scheduled. Verify that
// the target is still valid and the previous attempt did not save a snapshot.
func (s *Server) retryStillValid(parent, planID int64, agent, params string, attempt int) error {
	var group string
	err := s.db.QueryRow("SELECT grp FROM agents WHERE id=? AND removed=0 AND NOT EXISTS(SELECT 1 FROM snapshots WHERE job_id=?)", agent, parent).Scan(&group)
	if err != nil {
		return errors.New("Maschine nicht verfügbar oder Backup bereits gespeichert")
	}
	if attempt > s.settingInt("backup_retries", 1) {
		return errors.New("Automatische Wiederholung deaktiviert")
	}
	var bp proto.BackupParams
	if json.Unmarshal([]byte(params), &bp) != nil {
		return errors.New("Ungültige Backup-Parameter")
	}
	return s.checkRetryPlan(planID, agent, group, bp.Kind, attempt > 0)
}
