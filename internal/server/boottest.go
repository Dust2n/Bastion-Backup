package server

import (
	"errors"
	"fmt"
	"net/http"
	"slices"
	"time"

	"bastion/internal/proto"
)

// Each schedule follows one stable guest ID, even across VM renames.
// Reserved scopes identify machine backups without a guest ID.
type bootRule struct {
	RecoverySwitch string `json:"recovery_switch"`
	Source         string `json:"source"`
	VM             string `json:"vm"`
	Target         string `json:"target"`
	Storage        string `json:"storage"`
	Day            int    `json:"day"` // -1 daily, 0 Sunday ... 6 Saturday
	Clock          string `json:"clock"`
}

type bootParams struct {
	proto.RestoreVMParams
	Source string `json:"source"`
}

func checkKind(scope string) string {
	switch scope {
	case "@check-files":
		return "files"
	case "@check-image":
		return "image"
	case "@check-vm":
		return proto.KindVM
	}
	return ""
}
func (s *Server) bootInput(rule bootRule) (bootParams, error) {
	var p bootParams
	p.Source, p.GuestID = rule.Source, rule.VM
	if rule.Source == "" || rule.VM == "" {
		return p, errors.New("VM und Quellhost auswählen")
	}
	kind := checkKind(rule.VM)
	if kind != "" || rule.VM == proto.ImageTest {
		if kind == "" {
			kind = "image"
		}
		var broken bool
		if err := s.db.QueryRow(`SELECT id,damaged<>0 OR (verified<>0 AND verify_ok<>1) FROM snapshots WHERE deleted=0 AND agent_id=? AND kind=? ORDER BY time DESC,rowid DESC LIMIT 1`, rule.Source, kind).Scan(&p.SnapshotID, &broken); err != nil {
			return p, errors.New("Keine passende Sicherung für diese Maschine vorhanden")
		}
		if rule.VM != proto.ImageTest {
			return p, nil
		}
		if broken {
			return p, errors.New("Das neueste Systemabbild hat einen Prüffehler")
		}
		snap, err := s.loadSnapshot(p.SnapshotID)
		if err != nil {
			return p, err
		}
		if _, err = snap.ImageDisks(); err != nil {
			return p, err
		}
		p.Volume = snap.Hostname
	} else {
		backups := s.vmBackups(rule.Source)[[2]string{rule.Source, rule.VM}]
		if len(backups) == 0 {
			return p, errors.New("Kein VM-Backup für diesen Gast vorhanden")
		}
		if backups[0].Damaged {
			return p, errors.New("Die neueste Sicherung ist beschädigt oder hat einen Prüffehler")
		}
		p.SnapshotID, p.Volume = backups[0].SnapshotID, backups[0].Volume
		if p.Volume == "" {
			return p, errors.New("Kein VM-Name im Backup")
		}
	}
	for _, target := range s.vmTargets() {
		if target.AgentID != rule.Target || !target.Target.BootTest {
			continue
		}
		if !target.Online {
			return p, errors.New("Testhost ist offline")
		}
		if rule.VM == proto.ImageTest {
			nets := target.Target.Switches
			if target.Target.Kind == "proxmox" {
				nets = target.Target.Bridges
			}
			if !target.Target.ImageVM || !target.Target.ImageBootTest || rule.RecoverySwitch == "" || !slices.Contains(nets, rule.RecoverySwitch) {
				return p, errors.New("Aktuellen Testhost und Rettungsnetz für das Systemabbild wählen")
			}
			p.RecoverySwitch = rule.RecoverySwitch
		}
		switch target.Target.Kind {
		case "hyperv":
			if rule.Storage == "" {
				return p, nil
			}
		case "proxmox":
			for _, st := range target.Target.Storages {
				if st.Name == rule.Storage && st.Name != "" {
					p.Storage = st.Name
					return p, nil
				}
			}
		}
		return p, errors.New("Test-Speicherort ist nicht verfügbar")
	}
	return p, errors.New("Kein Testhost mit geeignetem Bastion-Agent verfügbar")
}

func (s *Server) queueBootTest(rule bootRule, by string) (int64, error) {
	s.enqueueMu.Lock()
	defer s.enqueueMu.Unlock()
	params, err := s.bootInput(rule)
	if err != nil {
		return 0, err
	}
	var count int
	if err := s.db.QueryRow(`SELECT count(*) FROM jobs WHERE type IN ('test_vm','verify') AND status IN ('queued','running')
 AND json_extract(params,'$.source')=? AND json_extract(params,'$.vm')=?`, rule.Source, rule.VM).Scan(&count); err != nil {
		return 0, err
	}
	if count > 0 {
		return 0, errors.New("Dieser Test läuft bereits oder ist eingeplant")
	}
	if checkKind(rule.VM) != "" {
		id, err := s.startVerifyFor(params.SnapshotID, by, rule.Source, rule.VM)
		if err == nil {
			s.audit(by, "verify", fmt.Sprintf("#%d %s", id, params.SnapshotID))
		}
		return id, err
	}
	id, err := s.enqueueLocked(rule.Target, 0, proto.JobBootTest, params, by, retryInfo{})
	if err == nil {
		s.audit(by, "test_vm", fmt.Sprintf("#%d %s / %s → %s", id, params.SnapshotID, params.Volume, rule.Target))
	}
	return id, err
}

func (s *Server) handleBootTest(w http.ResponseWriter, r *http.Request, u *user) {
	if r.Method == "GET" {
		source, vm := r.URL.Query().Get("source"), r.URL.Query().Get("vm")
		var rule bootRule
		var saved any
		if s.db.QueryRow("SELECT source,vm,target,storage,recovery_switch,weekday,clock FROM boot_rules WHERE source=? AND vm=?", source, vm).Scan(&rule.Source, &rule.VM, &rule.Target, &rule.Storage, &rule.RecoverySwitch, &rule.Day, &rule.Clock) == nil {
			saved = rule
		}
		recent := s.queryJobs(`WHERE j.type IN ('test_vm','verify') AND json_extract(j.params,'$.source')=? AND json_extract(j.params,'$.vm')=?`, []any{source, vm}, 5)
		writeJSON(w, map[string]any{"rule": saved, "recent": recent, "zone": time.Now().Format("MST")})
		return
	}
	var rule bootRule
	if readJSON(r, &rule) != nil || rule.VM == "" || rule.Source == "" {
		httpErr(w, 400, "VM fehlt")
		return
	}
	if r.Method == "POST" {
		id, err := s.queueBootTest(rule, u.Name)
		if err != nil {
			httpErr(w, 409, "%v", err)
			return
		}
		writeJSON(w, map[string]int64{"job_id": id})
		return
	}
	var err error
	if r.Method == "DELETE" {
		_, err = s.db.Exec("DELETE FROM boot_rules WHERE source=? AND vm=?", rule.Source, rule.VM)
	} else {
		h, m, e := parseClock(rule.Clock)
		if e != nil || rule.Day < -1 || rule.Day > 6 {
			httpErr(w, 400, "Uhrzeit oder Wochentag ungültig")
			return
		}
		if _, e = s.bootInput(rule); e != nil {
			httpErr(w, 400, "%v", e)
			return
		}
		rule.Clock = fmt.Sprintf("%02d:%02d", h, m)
		_, err = s.db.Exec(`INSERT INTO boot_rules(source,vm,target,storage,recovery_switch,weekday,clock) VALUES(?,?,?,?,?,?,?)
  ON CONFLICT(source,vm) DO UPDATE SET target=excluded.target,storage=excluded.storage,recovery_switch=excluded.recovery_switch,weekday=excluded.weekday,clock=excluded.clock`, rule.Source, rule.VM, rule.Target, rule.Storage, rule.RecoverySwitch, rule.Day, rule.Clock)
	}
	if err != nil {
		httpErr(w, 500, "Testzeitplan konnte nicht geändert werden")
		return
	}
	s.audit(u.Name, "test_vm_schedule", r.Method+" "+jsonStr(rule))
	writeJSON(w, map[string]bool{"ok": true})
}

func (s *Server) scheduledBootTests(last, cur time.Time) {
	// An unavailable target must not leave the snapshot pinned indefinitely.
	if expired, err := s.db.Query(`UPDATE jobs SET status='failed',finished=?,message='Starttest nach einer Stunde in der Warteschlange verworfen' WHERE type='test_vm' AND status='queued' AND created<? RETURNING id`, cur.Unix(), cur.Unix()-3600); err == nil {
		var ids []int64
		for expired.Next() {
			var id int64
			if expired.Scan(&id) == nil {
				ids = append(ids, id)
			}
		}
		expired.Close()
		for _, id := range ids {
			s.publishJob(id)
			s.bg("notifyFailure", func() { s.notifyFailure(id) })
		}
	}
	// Do not start a resource-intensive VM test hours after its window.
	if cur.Sub(last) > 2*time.Minute {
		last = cur.Add(-time.Minute)
	}
	date := cur.Format(time.DateOnly)
	rows, err := s.db.Query("SELECT source,vm,target,storage,recovery_switch,weekday,clock FROM boot_rules WHERE (weekday=-1 OR weekday=?) AND last_day<>?", int(cur.Weekday()), date)
	if err != nil {
		return
	}
	var due []bootRule
	for rows.Next() {
		var r bootRule
		if rows.Scan(&r.Source, &r.VM, &r.Target, &r.Storage, &r.RecoverySwitch, &r.Day, &r.Clock) != nil {
			continue
		}
		h, m, e := parseClock(r.Clock)
		at := time.Date(cur.Year(), cur.Month(), cur.Day(), h, m, 0, 0, cur.Location())
		if e == nil && at.After(last) && !at.After(cur) {
			due = append(due, r)
		}
	}
	rows.Close()
	for _, r := range due {
		res, err := s.db.Exec("UPDATE boot_rules SET last_day=? WHERE source=? AND vm=? AND last_day<>? AND target=? AND storage=? AND recovery_switch=? AND weekday=? AND clock=?", date, r.Source, r.VM, date, r.Target, r.Storage, r.RecoverySwitch, r.Day, r.Clock)
		if err != nil {
			continue
		}
		if n, _ := res.RowsAffected(); n != 1 {
			continue
		}
		if _, err := s.queueBootTest(r, "Zeitplan"); err != nil {
			typ, agent := proto.JobBootTest, r.Target
			if checkKind(r.VM) != "" {
				typ, agent = jobVerify, ""
			}
			result, e := s.db.Exec(`INSERT INTO jobs(agent_id,type,params,status,created,finished,message,created_by) VALUES(?,?,?,'failed',?,?,?,'Zeitplan')`, agent, typ, jsonStr(r), now(), now(), err.Error())
			if e == nil {
				id, _ := result.LastInsertId()
				s.publishJob(id)
				s.bg("notifyFailure", func() { s.notifyFailure(id) })
			}
		}
	}
}

// Include saved schedules even if retention has expired the last backup.
func (s *Server) machineTestScopes(id string) map[string]bool {
	scopes := map[string]bool{}
	rows, err := s.db.Query(`SELECT kind FROM snapshots WHERE agent_id=? AND deleted=0 GROUP BY kind`, id)
	if err == nil {
		for rows.Next() {
			var kind string
			if rows.Scan(&kind) == nil {
				scopes["@check-"+kind] = true
				if kind == "image" {
					scopes[proto.ImageTest] = true
				}
			}
		}
		rows.Close()
	}
	rows, err = s.db.Query("SELECT vm FROM boot_rules WHERE source=?", id)
	if err == nil {
		defer rows.Close()
		for rows.Next() {
			var key string
			if rows.Scan(&key) == nil && !scopes[key] {
				scopes[key] = false
			}
		}
	}
	return scopes
}
