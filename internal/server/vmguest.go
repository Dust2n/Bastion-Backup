package server

import (
	"encoding/json"
	"net/http"
	"sync"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

// Only the executing host can issue a ticket and complete the parent job.
// The cleartext secret never enters the job parameters or the audit log.
func (s *Server) handleVMGuest(w http.ResponseWriter, r *http.Request, p *principal) {
	id, status, typ, err := s.jobFor(r, p)
	if err != nil || status != "running" || (typ != proto.JobRestoreVM && typ != proto.JobBootTest) {
		httpErr(w, 403, "Kein laufender VM-Auftrag")
		return
	}
	if r.Method == http.MethodGet {
		var progress, result string
		if err := s.db.QueryRow("SELECT progress,result FROM vm_guest WHERE job_id=?", id).Scan(&progress, &result); err != nil {
			httpErr(w, 404, "Rettungsauftrag fehlt")
			return
		}
		var state proto.GuestState
		if json.Unmarshal([]byte(progress), &state.Progress) != nil || json.Unmarshal([]byte(result), &state.Result) != nil {
			httpErr(w, 500, "Ungültige Rückmeldung")
			return
		}
		writeJSON(w, state)
		return
	}
	var params string
	var job proto.RestoreVMParams
	if s.db.QueryRow("SELECT params FROM jobs WHERE id=? AND cancel=0", id).Scan(&params) != nil ||
		json.Unmarshal([]byte(params), &job) != nil || job.RecoverySwitch == "" || (typ == proto.JobBootTest && job.GuestID != proto.ImageTest) {
		httpErr(w, 400, "Kein Image-Auftrag")
		return
	}
	snap, err := s.loadSnapshot(job.SnapshotID)
	if err != nil || snap.Kind != "image" {
		httpErr(w, 400, "Kein Systemabbild")
		return
	}
	tx, err := s.db.Begin()
	if err != nil {
		httpErr(w, 500, "Datenbank nicht verfügbar")
		return
	}
	defer tx.Rollback()
	token := randToken(32)
	_, err = tx.Exec("INSERT INTO vm_guest(job_id) VALUES(?)", id)
	if err == nil {
		_, err = tx.Exec("INSERT INTO restore_tokens(hash,job_id,snapshot_id,agent_id,expires) VALUES(?,?,?,?,?)",
			sha(token), id, snap.ID, p.AgentID, now()+48*3600)
	}
	if err != nil || tx.Commit() != nil {
		httpErr(w, 409, "Rettungsticket konnte nicht ausgestellt werden")
		return
	}
	writeJSON(w, proto.RestoreTicket{JobID: id, SnapshotID: snap.ID, Token: token, ImageVM: true})
}

// Build once per running job, including after a server restart. Knowledge
// of a chunk hash alone must not grant access to another backup.
func (s *Server) guestChunkAllowed(p *principal, st *repo.Store, id repo.ID) bool {
	load := sync.OnceValues(func() (map[repo.ID]struct{}, error) {
		snap, err := s.loadSnapshot(p.RestoreSnap)
		if err != nil {
			return nil, err
		}
		refs := make(map[repo.ID]struct{})
		err = snap.Refs(st.Get, func(chunk repo.ID) { refs[chunk] = struct{}{} })
		return refs, err
	})
	actual, _ := s.guestRefs.LoadOrStore(p.RestoreJob, load)
	refs, err := actual.(func() (map[repo.ID]struct{}, error))()
	if err != nil {
		s.guestRefs.Delete(p.RestoreJob)
		return false
	}
	_, ok := refs[id]
	return ok
}
