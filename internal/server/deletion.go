package server

import (
	"database/sql"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"time"
)

// Deleting backups by hand is protected twice:
//
//   - Lock period (setting lock_days): a new backup can not be deleted before
//     snapshots.locked_until, by nobody and by no retention rule. The date is
//     stored with the backup, so a shorter period later on does not open it.
//   - Second person (setting delete_approval, on by default): an administrator
//     requests the deletion, another one approves it. Switching this off is
//     itself such a request.
//
// The retention rules of a plan need no approval.

const deletionSchema = `
CREATE TABLE IF NOT EXISTS deletion_requests(
  id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, ref TEXT NOT NULL, title TEXT NOT NULL,
  user_id INTEGER NOT NULL, user TEXT NOT NULL, time INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'open',
  decided_by TEXT NOT NULL DEFAULT '', decided INTEGER NOT NULL DEFAULT 0);
CREATE UNIQUE INDEX IF NOT EXISTS deletion_requests_open ON deletion_requests(kind,ref) WHERE state='open';
`

// kinds of requests
const (
	reqSnapshot    = "snapshot"     // ref: backup
	reqAgent       = "agent"        // ref: machine, all its backups
	reqApprovalOff = "approval_off" // switch the second person off
)

func (s *Server) approvalNeeded() bool { return s.setting("delete_approval", "1") != "0" }

// lockUntil is the end of the lock period of a backup stored at t.
func (s *Server) lockUntil(t int64) int64 {
	if d := s.settingInt("lock_days", 0); d > 0 {
		return t + int64(d)*86400
	}
	return 0
}

// dropSnapshots is the only place where backups are deleted by hand. It
// leaves locked ones alone and returns how many of each kind there were.
func (s *Server) dropSnapshots(db interface {
	Exec(string, ...any) (sql.Result, error)
	QueryRow(string, ...any) *sql.Row
}, column, value string) (dropped, locked int64, err error) {
	t := now()
	res, err := db.Exec(`UPDATE snapshots SET deleted=1 WHERE deleted=0 AND locked_until<=? AND `+column+`=?`, t, value)
	if err != nil {
		return 0, 0, err
	}
	dropped, _ = res.RowsAffected()
	err = db.QueryRow(`SELECT COUNT(*) FROM snapshots WHERE deleted=0 AND `+column+`=?`, value).Scan(&locked)
	return dropped, locked, err
}

func lockedText(until int64) string {
	return "Die Sicherung ist bis " + time.Unix(until, 0).Format("02.01.2006, 15:04") + " Uhr gegen Löschen gesperrt"
}

func (s *Server) handleSnapshotDelete(w http.ResponseWriter, r *http.Request, u *user) {
	id := r.PathValue("id")
	var until int64
	if err := s.db.QueryRow(`SELECT locked_until FROM snapshots WHERE id=? AND deleted=0`, id).Scan(&until); err != nil {
		httpErr(w, 404, "Sicherung nicht gefunden")
		return
	}
	if until > now() {
		httpErr(w, 409, "%s", lockedText(until))
		return
	}
	if s.approvalNeeded() {
		httpErr(w, 409, "Das Löschen braucht die Freigabe eines zweiten Administrators. Bitte die Löschung beantragen.")
		return
	}
	if _, _, err := s.dropSnapshots(s.db, "id", id); err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	s.audit(u.Name, "snapshot_delete", id)
	writeJSON(w, map[string]string{"ok": "1"})
}

// requestDeletion stores a request and tells the administrators.
func (s *Server) requestDeletion(kind, ref, title string, u *user) error {
	if _, err := s.db.Exec(`INSERT INTO deletion_requests(kind,ref,title,user_id,user,time) VALUES(?,?,?,?,?,?)`,
		kind, ref, title, u.ID, u.Name, now()); err != nil {
		var n int
		s.db.QueryRow(`SELECT COUNT(*) FROM deletion_requests WHERE kind=? AND ref=? AND state='open'`, kind, ref).Scan(&n)
		if n > 0 {
			return errors.New("Dafür wartet schon ein Antrag auf Freigabe")
		}
		return err
	}
	s.audit(u.Name, kind+"_delete_request", title)
	s.bg("requestMail", func() {
		if err := s.sendMail("[Bastion] Freigabe nötig: "+title,
			u.Name+" beantragt: "+title+"\n\nEin anderer Administrator entscheidet unter Verwaltung → Freigaben:\n"+s.PublicURL()); err != nil {
			s.log.Printf("E-Mail zur Freigabe nicht versendet: %v", err)
		}
	})
	return nil
}

func (s *Server) handleDeletionRequest(w http.ResponseWriter, r *http.Request, u *user) {
	var req struct {
		SnapshotID  string `json:"snapshot_id"`
		ApprovalOff bool   `json:"approval_off"`
	}
	if err := readJSON(r, &req); err != nil || (req.SnapshotID == "") == !req.ApprovalOff {
		httpErr(w, 400, "ungültige Anfrage")
		return
	}
	if !s.approvalNeeded() {
		httpErr(w, 409, "Die Freigabe durch eine zweite Person ist ausgeschaltet")
		return
	}
	s.closeGoneRequests()
	kind, ref, title := reqApprovalOff, "", "Freigabe durch eine zweite Person abschalten"
	if req.ApprovalOff {
		if !allowed(u.Role, "super") {
			httpErr(w, 403, "keine Berechtigung (Rolle %s nötig)", roleNames["super"])
			return
		}
	} else {
		var host string
		var at, until int64
		if err := s.db.QueryRow(`SELECT COALESCE(a.hostname,'?'),s.time,s.locked_until FROM snapshots s LEFT JOIN agents a ON a.id=s.agent_id
			WHERE s.id=? AND s.deleted=0`, req.SnapshotID).Scan(&host, &at, &until); err != nil {
			httpErr(w, 404, "Sicherung nicht gefunden")
			return
		}
		if until > now() {
			httpErr(w, 409, "%s", lockedText(until))
			return
		}
		kind, ref = reqSnapshot, req.SnapshotID
		title = fmt.Sprintf("Sicherung von %s vom %s löschen", host, time.Unix(at, 0).Format("02.01.2006, 15:04"))
	}
	if err := s.requestDeletion(kind, ref, title, u); err != nil {
		httpErr(w, 409, "%v", err)
		return
	}
	writeJSON(w, map[string]string{"ok": "1"})
}

// closeGoneRequests ends requests a retention rule has overtaken.
func (s *Server) closeGoneRequests() {
	s.db.Exec(`UPDATE deletion_requests SET state='gone',decided=? WHERE state='open' AND (
		kind='snapshot' AND NOT EXISTS(SELECT 1 FROM snapshots WHERE id=ref AND deleted=0) OR
		kind='agent' AND NOT EXISTS(SELECT 1 FROM snapshots WHERE agent_id=ref AND deleted=0))`, now())
}

type deletionRequest struct {
	ID         int64  `json:"id"`
	Kind       string `json:"kind"`
	Title      string `json:"title"`
	User       string `json:"user"`
	Own        bool   `json:"own"`
	Time       int64  `json:"time"`
	State      string `json:"state"` // open, approved, rejected, withdrawn, gone
	By         string `json:"by,omitempty"`
	SnapshotID string `json:"snapshot_id,omitempty"`
}

func (s *Server) handleDeletionRequests(w http.ResponseWriter, r *http.Request, u *user) {
	s.closeGoneRequests()
	rows, err := s.db.Query(`SELECT id,kind,ref,title,user_id,user,time,state,decided_by FROM deletion_requests
		ORDER BY state='open' DESC, id DESC LIMIT 500`)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	defer rows.Close()
	out := []deletionRequest{}
	for rows.Next() {
		var x deletionRequest
		var ref string
		var uid int64
		rows.Scan(&x.ID, &x.Kind, &ref, &x.Title, &uid, &x.User, &x.Time, &x.State, &x.By)
		x.Own = uid == u.ID || strings.EqualFold(x.User, u.Name)
		if x.Kind == reqSnapshot {
			x.SnapshotID = ref
		}
		out = append(out, x)
	}
	writeJSON(w, out)
}

// handleDeletionDecision approves or rejects a request. Whoever made it can
// only withdraw it.
func (s *Server) handleDeletionDecision(approve bool) func(http.ResponseWriter, *http.Request, *user) {
	return func(w http.ResponseWriter, r *http.Request, u *user) {
		s.closeGoneRequests()
		tx, err := s.db.Begin()
		if err != nil {
			httpErr(w, 500, "%v", err)
			return
		}
		defer tx.Rollback()
		state := "rejected"
		if approve {
			state = "approved"
		}
		// first the write: a second decision at the same time waits here
		res, err := tx.Exec(`UPDATE deletion_requests SET state=?,decided_by=?,decided=? WHERE id=? AND state='open'`, state, u.Name, now(), pathID(r))
		if err != nil {
			httpErr(w, 500, "%v", err)
			return
		}
		if n, _ := res.RowsAffected(); n == 0 {
			httpErr(w, 409, "Der Antrag ist nicht mehr offen")
			return
		}
		var x deletionRequest
		var ref string
		var uid int64
		if err := tx.QueryRow(`SELECT id,kind,ref,title,user_id,user,time FROM deletion_requests WHERE id=?`, pathID(r)).
			Scan(&x.ID, &x.Kind, &ref, &x.Title, &uid, &x.User, &x.Time); err != nil {
			httpErr(w, 500, "%v", err)
			return
		}
		own := uid == u.ID || strings.EqualFold(x.User, u.Name)
		if own && approve {
			httpErr(w, 403, "Den eigenen Antrag muss eine zweite Person freigeben")
			return
		}
		if own {
			tx.Exec(`UPDATE deletion_requests SET state='withdrawn' WHERE id=?`, x.ID)
		}
		note := ""
		if approve {
			// otherwise one person could create a second account on the spot
			var fresh int
			tx.QueryRow(`SELECT COUNT(*) FROM users WHERE id=? AND source='' AND created>=?`, u.ID, x.Time).Scan(&fresh)
			if fresh > 0 {
				httpErr(w, 403, "Dieses Konto ist jünger als der Antrag und kann ihn nicht freigeben")
				return
			}
			if x.Kind == reqApprovalOff {
				_, err = tx.Exec(`INSERT INTO settings(key,value) VALUES('delete_approval','0') ON CONFLICT(key) DO UPDATE SET value='0'`)
			} else {
				column := "id"
				if x.Kind == reqAgent {
					column = "agent_id"
				}
				var dropped, locked int64
				dropped, locked, err = s.dropSnapshots(tx, column, ref)
				if err == nil && dropped == 0 {
					httpErr(w, 409, "Die Sicherung ist noch gegen Löschen gesperrt")
					return
				}
				if locked > 0 {
					note = fmt.Sprintf(" (%d noch gesperrte Sicherungen bleiben)", locked)
				}
			}
			if err != nil {
				httpErr(w, 500, "%v", err)
				return
			}
		}
		if err := tx.Commit(); err != nil {
			httpErr(w, 500, "%v", err)
			return
		}
		action := x.Kind + "_delete_denied"
		if approve {
			action = x.Kind + "_delete_approved"
		} else if own {
			action = x.Kind + "_delete_withdrawn"
		}
		s.audit(u.Name, action, x.Title+", beantragt von "+x.User+note)
		writeJSON(w, map[string]string{"ok": "1", "note": strings.TrimSpace(note)})
	}
}
