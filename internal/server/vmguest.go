package server

import (
	"bytes"
	"encoding/json"
	"net/http"
	"slices"
	"sync"
	"sync/atomic"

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

// refSet is the sorted list of chunks a snapshot refers to.
type refSet struct {
	load func() ([]repo.ID, error)
	used atomic.Int64
}

// snapshotRefs returns all chunks of a snapshot, or only those of its file
// lists, which is all a backup needs of its predecessor.
func (s *Server) snapshotRefs(snapID string, listsOnly bool, st *repo.Store) ([]repo.ID, error) {
	key := snapID
	if listsOnly {
		key += "/lists"
	}
	x, ok := s.snapRefs.Load(key)
	if !ok {
		x, _ = s.snapRefs.LoadOrStore(key, &refSet{load: sync.OnceValues(func() ([]repo.ID, error) {
			snap, err := s.loadSnapshot(snapID)
			if err != nil {
				return nil, err
			}
			var refs []repo.ID
			if listsOnly {
				for _, v := range snap.Volumes {
					refs = append(refs, v.Tree...)
				}
			} else if err := snap.Refs(st.Get, func(id repo.ID) { refs = append(refs, id) }); err != nil {
				return nil, err
			}
			slices.SortFunc(refs, compareID)
			return slices.Clip(slices.Compact(refs)), nil
		})})
	}
	r := x.(*refSet)
	refs, err := r.load()
	if err != nil {
		s.snapRefs.CompareAndDelete(key, r) // the next request tries again
		return nil, err
	}
	r.used.Store(now())
	return refs, nil
}

func compareID(a, b repo.ID) int { return bytes.Compare(a[:], b[:]) }

// forgetRefs drops the lists no restore has used for ten minutes.
func (s *Server) forgetRefs() {
	s.snapRefs.Range(func(id, x any) bool {
		if used := x.(*refSet).used.Load(); used > 0 && used < now()-600 {
			s.snapRefs.Delete(id)
		}
		return true
	})
}

// chunkAllowed: knowledge of a chunk hash alone must not grant access to
// another backup. A restore reads the backup it was started for, a running
// backup the file lists of its predecessor.
func (s *Server) chunkAllowed(p *principal, st *repo.Store, id repo.ID) bool {
	type source struct {
		snap      string
		listsOnly bool
	}
	var from []source
	if p.restore() {
		from = []source{{snap: p.RestoreSnap}}
	} else {
		rows, err := s.db.Query(`SELECT DISTINCT COALESCE(CASE WHEN type='backup' THEN json_extract(params,'$.parent') ELSE json_extract(params,'$.snapshot_id') END,''),type='backup'
			FROM jobs WHERE agent_id=? AND status='running' AND type IN ('backup','restore_files','restore_vm','test_vm')`, p.AgentID)
		if err != nil {
			return false
		}
		for rows.Next() {
			var x source
			if rows.Scan(&x.snap, &x.listsOnly) == nil && x.snap != "" {
				from = append(from, x)
			}
		}
		rows.Close()
	}
	for _, x := range from {
		if refs, err := s.snapshotRefs(x.snap, x.listsOnly, st); err == nil {
			if _, ok := slices.BinarySearchFunc(refs, id, compareID); ok {
				return true
			}
		}
	}
	return false
}
