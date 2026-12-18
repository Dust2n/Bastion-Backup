package server

import (
	"time"

	"bastion/internal/proto"
)

// One record per observed UTC day. No observation is not a failed run:
// retention, an offline source or an unscheduled day may all leave a gap.
type vmDay struct {
	At        int64  `json:"at"`
	Snapshot  string `json:"snapshot,omitempty"`
	FailedJob int64  `json:"failed_job,omitempty"`
	// Link to the newest failure even when a later successful backup won the day.
	LastFailure int64 `json:"last_failure,omitempty"`
	Failures    int   `json:"failures,omitempty"`
	Damaged     bool  `json:"unusable,omitempty"`
}

func (s *Server) singleVMID(agentID string, bp *proto.BackupParams) string {
	if bp.Kind != proto.KindVM || len(bp.Paths) != 1 || bp.Paths[0] == "" {
		return ""
	}
	var id string
	if err := s.db.QueryRow(`SELECT min(id) FROM vms WHERE agent_id=? AND gone=0 AND name=? COLLATE NOCASE HAVING count(*)=1`, agentID, bp.Paths[0]).Scan(&id); err != nil {
		return ""
	}
	return id
}

func (s *Server) fillVMHistory(vms map[string][]vmRow, points map[[2]string][]vmBackup, at int64) error {
	const day = 86400
	start := time.Unix(at, 0).UTC().Truncate(24*time.Hour).AddDate(0, 0, -13).Unix()
	// Older and multi-VM jobs have no unambiguous per-guest result.
	rows, err := s.db.Query(`SELECT agent_id, json_extract(params,'$.selected_vm_id'),id,finished
   FROM jobs WHERE type='backup' AND status='failed' AND finished BETWEEN ? AND ?
    AND CASE WHEN json_valid(params) THEN json_extract(params,'$.selected_vm_id') IS NOT NULL END
    ORDER BY finished DESC,id DESC`, start, at)
	if err != nil {
		return err
	}
	defer rows.Close()
	failures := make(map[[2]string][]vmDay)
	for rows.Next() {
		var host, id string
		var j vmDay
		if err := rows.Scan(&host, &id, &j.FailedJob, &j.At); err != nil {
			return err
		}
		k := [2]string{host, id}
		failures[k] = append(failures[k], j)
	}
	if err := rows.Err(); err != nil {
		return err
	}
	for host, list := range vms {
		for i := range list {
			v := &list[i]
			k := [2]string{host, v.ID}
			var days [14]vmDay
			for _, b := range points[k] {
				if b.Time < start {
					break
				}
				if b.Time > at {
					continue
				}
				d := &days[(b.Time-start)/day]
				if d.At == 0 {
					*d = vmDay{At: b.Time, Snapshot: b.SnapshotID, Damaged: b.Damaged}
				}
			}
			// Failures are newest first. Only the first can supersede the
			// day's newest surviving snapshot, but all count towards the total.
			for _, failure := range failures[k] {
				d := &days[(failure.At-start)/day]
				if failure.At > d.At {
					*d = failure
				} else if d.Failures == 0 {
					d.LastFailure = failure.FailedJob
				}
				d.Failures++
			}
			for _, d := range days {
				if d.At != 0 {
					v.History = append(v.History, d)
				}
			}
		}
	}
	return nil
}
