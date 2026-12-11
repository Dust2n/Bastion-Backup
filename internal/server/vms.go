package server

import (
	"encoding/json"
	"net/http"
	"sort"
	"strings"

	"bastion/internal/hyperv"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

// Virtual machines of Hyper-V hosts. The agent on a host reports its VMs
// every few minutes; the backups of a VM are the volumes with its ID in the
// VM backups of that host. A VM that was removed from the host stays in the
// list as long as it has backups.

// vmRow is one VM as shown in the web interface.
type vmRow struct {
	AgentID     string `json:"agent_id"`
	ID          string `json:"id"`
	Name        string `json:"name"`
	State       string `json:"state"`
	Generation  int    `json:"generation,omitempty"`
	CPUs        int    `json:"cpus,omitempty"`
	Memory      int64  `json:"memory,omitempty"`
	Disks       int    `json:"disks"`
	DiskBytes   int64  `json:"disk_bytes"`
	Seen        int64  `json:"seen"`           // last reported by the host
	Gone        int64  `json:"gone,omitempty"` // no longer on the host since
	LastBackup  int64  `json:"last_backup"`
	Consistency string `json:"consistency,omitempty"` // of the last backup
	Backups     int    `json:"backups"`
}

// vmBackup is a backup of one VM: a volume of a VM snapshot.
type vmBackup struct {
	SnapshotID  string `json:"snapshot_id"`
	Time        int64  `json:"time"`
	PlanID      int64  `json:"plan_id"`
	PlanName    string `json:"plan_name"`
	Consistency string `json:"consistency"`
	Size        int64  `json:"size"`
	Keep        bool   `json:"keep"`
	name        string
}

// saveVMs stores the VM list a host reported.
func (s *Server) saveVMs(agentID string, vms []hyperv.VM) {
	t := now()
	tx, err := s.db.Begin()
	if err != nil {
		return
	}
	defer tx.Rollback()
	ids := make([]any, 0, len(vms)+2)
	ids = append(ids, t, agentID)
	for _, vm := range vms {
		if vm.ID == "" {
			continue
		}
		if _, err := tx.Exec(`INSERT INTO vms(agent_id,id,name,state,data,seen,gone) VALUES(?,?,?,?,?,?,0)
			ON CONFLICT(agent_id,id) DO UPDATE SET name=excluded.name,state=excluded.state,data=excluded.data,seen=excluded.seen,gone=0`,
			agentID, vm.ID, vm.Name, vm.State, jsonStr(vm), t); err != nil {
			return
		}
		ids = append(ids, vm.ID)
	}
	q := `UPDATE vms SET gone=? WHERE agent_id=? AND gone=0`
	if len(ids) > 2 {
		q += ` AND id NOT IN (?` + strings.Repeat(",?", len(ids)-3) + `)`
	}
	if _, err := tx.Exec(q, ids...); err != nil {
		return
	}
	tx.Commit()
}

// vmBackups returns the backups of the VMs of one host (all hosts if
// agentID is empty), keyed by agent ID and VM ID, newest first.
func (s *Server) vmBackups(agentID string) map[[2]string][]vmBackup {
	out := map[[2]string][]vmBackup{}
	rows, err := s.db.Query(`SELECT s.id,s.agent_id,s.plan_id,COALESCE(p.name,''),s.time,s.keep,s.data
		FROM snapshots s LEFT JOIN plans p ON p.id=s.plan_id
		WHERE s.kind=? AND s.deleted=0 AND (?='' OR s.agent_id=?) ORDER BY s.time DESC, s.rowid DESC`, proto.KindVM, agentID, agentID)
	if err != nil {
		return out
	}
	defer rows.Close()
	for rows.Next() {
		var b vmBackup
		var agent, data string
		if rows.Scan(&b.SnapshotID, &agent, &b.PlanID, &b.PlanName, &b.Time, &b.Keep, &data) != nil {
			continue
		}
		var snap struct {
			Volumes []repo.Volume `json:"volumes"`
		}
		if json.Unmarshal([]byte(data), &snap) != nil {
			continue
		}
		for _, v := range snap.Volumes {
			if v.FS != "hyperv" || v.Root == "" {
				continue
			}
			x := b
			x.Consistency = strings.TrimPrefix(v.Snapshot, "hyperv-")
			x.Size = v.Size
			x.name = v.Key
			k := [2]string{agent, v.Root}
			out[k] = append(out[k], x)
		}
	}
	return out
}

// listVMs returns the VMs of one host (all hosts if agentID is empty),
// sorted by name: those the host reports, and removed ones that still
// have backups.
func (s *Server) listVMs(agentID string) map[string][]vmRow {
	backups := s.vmBackups(agentID)
	out := map[string][]vmRow{}
	seen := map[[2]string]bool{}
	rows, err := s.db.Query(`SELECT agent_id,id,name,state,data,seen,gone FROM vms WHERE ?='' OR agent_id=?`, agentID, agentID)
	if err == nil {
		for rows.Next() {
			var r vmRow
			var data string
			if rows.Scan(&r.AgentID, &r.ID, &r.Name, &r.State, &data, &r.Seen, &r.Gone) != nil {
				continue
			}
			var vm hyperv.VM
			json.Unmarshal([]byte(data), &vm)
			r.Generation, r.CPUs, r.Memory, r.Disks = vm.Generation, vm.CPUs, vm.MemoryStartup, len(vm.Disks)
			for _, d := range vm.Disks {
				r.DiskBytes += d.Size
			}
			k := [2]string{r.AgentID, r.ID}
			seen[k] = true
			if r.Gone != 0 && len(backups[k]) == 0 {
				continue
			}
			out[r.AgentID] = append(out[r.AgentID], r)
		}
		rows.Close()
	}
	// backed up before the host reported its VMs (older agent), or removed
	// from the database together with a merged agent
	for k, b := range backups {
		if !seen[k] {
			out[k[0]] = append(out[k[0]], vmRow{AgentID: k[0], ID: k[1], Name: b[0].name, State: "", Disks: 0, DiskBytes: b[0].Size, Gone: b[0].Time})
		}
	}
	for a, list := range out {
		for i := range list {
			if b := backups[[2]string{a, list[i].ID}]; len(b) > 0 {
				list[i].LastBackup, list[i].Consistency, list[i].Backups = b[0].Time, b[0].Consistency, len(b)
				if list[i].DiskBytes == 0 {
					list[i].DiskBytes = b[0].Size // the host did not know the sizes
				}
			}
		}
		sort.Slice(list, func(i, j int) bool { return strings.ToLower(list[i].Name) < strings.ToLower(list[j].Name) })
	}
	return out
}

// handleVM returns one VM with its settings and backups.
func (s *Server) handleVM(w http.ResponseWriter, r *http.Request, u *user) {
	agentID, vmID := r.PathValue("id"), r.PathValue("vm")
	var host string
	var lastSeen, removed int64
	if err := s.db.QueryRow(`SELECT hostname,last_seen,removed FROM agents WHERE id=?`, agentID).Scan(&host, &lastSeen, &removed); err != nil {
		httpErr(w, 404, "Rechner nicht gefunden")
		return
	}
	var row *vmRow
	for _, v := range s.listVMs(agentID)[agentID] {
		if v.ID == vmID {
			row = &v
			break
		}
	}
	if row == nil {
		httpErr(w, 404, "VM nicht gefunden")
		return
	}
	var vm *hyperv.VM
	var data string
	if s.db.QueryRow(`SELECT data FROM vms WHERE agent_id=? AND id=?`, agentID, vmID).Scan(&data) == nil {
		json.Unmarshal([]byte(data), &vm)
	}
	backups := s.vmBackups(agentID)[[2]string{agentID, vmID}]
	if backups == nil {
		backups = []vmBackup{}
	}
	// the VM plans of the host
	plans := []map[string]any{}
	for _, p := range s.vmPlansOf(agentID) {
		plans = append(plans, map[string]any{"id": p.ID, "name": p.Name, "paths": p.Paths})
	}
	writeJSON(w, map[string]any{
		"host":    map[string]any{"id": agentID, "hostname": host, "online": now()-lastSeen < 120 && removed == 0, "removed": removed},
		"vm":      row,
		"info":    vm,
		"backups": backups,
		"plans":   plans,
		"jobs":    s.queryJobs(`WHERE j.agent_id=? AND j.type='backup' AND j.params LIKE ?`, []any{agentID, `%"kind":"vm"%`}, 20),
	})
}

// vmPlans returns the VM plans that include the host.
func (s *Server) vmPlansOf(agentID string) []*plan {
	var ids []int64
	rows, err := s.db.Query(`SELECT id FROM plans WHERE kind=? ORDER BY lower(name)`, proto.KindVM)
	if err != nil {
		return nil
	}
	for rows.Next() {
		var id int64
		rows.Scan(&id)
		ids = append(ids, id)
	}
	rows.Close()
	var out []*plan
	for _, id := range ids {
		p, err := s.getPlan(id)
		if err != nil {
			continue
		}
		for _, a := range s.planAgents(p) {
			if a == agentID {
				out = append(out, p)
				break
			}
		}
	}
	return out
}
