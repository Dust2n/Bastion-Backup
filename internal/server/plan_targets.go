package server

import (
	"encoding/json"
	"fmt"
	"net/http"
	"strings"

	"bastion/internal/proto"
)

// The picker needs only current inventory, never backup history or snapshot data.
func (s *Server) planInventory() ([]agentRow, error) {
	rows, err := s.db.Query(`SELECT id,hostname,COALESCE(os,''),os_version,ips,grp,machine_type,COALESCE(vm_target,'')<>'',COALESCE(layout,'') FROM agents WHERE removed=0 AND imported=0 ORDER BY lower(hostname)`)
	if err != nil {
		return nil, err
	}
	out := []agentRow{}
	byID := map[string]int{}
	defer rows.Close()
	for rows.Next() {
		var a agentRow
		var ips, lay string
		if err := rows.Scan(&a.ID, &a.Hostname, &a.OS, &a.OSVersion, &ips, &a.Group, &a.MachineType, &a.Hypervisor, &lay); err != nil {
			return nil, err
		}
		json.Unmarshal([]byte(ips), &a.IPs)
		a.Volumes = layoutVolumes(lay)
		byID[a.ID] = len(out)
		out = append(out, a)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	rows, err = s.db.Query(`SELECT agent_id,id,name FROM vms WHERE gone=0 ORDER BY lower(name)`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var v vmRow
		if err := rows.Scan(&v.AgentID, &v.ID, &v.Name); err != nil {
			return nil, err
		}
		if i, ok := byID[v.AgentID]; ok {
			out[i].VMs = append(out[i].VMs, v)
		}
	}
	return out, rows.Err()
}

func (s *Server) handlePlanInventory(w http.ResponseWriter, r *http.Request, u *user) {
	list, err := s.planInventory()
	if err != nil {
		httpErr(w, 500, "Maschinen konnten nicht geladen werden: %v", err)
		return
	}
	writeJSON(w, list)
}

// Agent rules never implicitly include a host's guests. Store guest IDs scoped
// to the host, translating them to the agent's name-based protocol at dispatch.
type planSelection struct {
	direct map[string]bool
	guests map[string]map[string]bool
}

func (p *plan) selection() planSelection {
	x := planSelection{map[string]bool{}, map[string]map[string]bool{}}
	for _, t := range p.Targets {
		if strings.HasPrefix(t, "vm:") && p.Kind == "image" {
			host, id, ok := strings.Cut(t[3:], ":")
			if !ok || host == "" || id == "" {
				continue
			}
			if x.guests[host] == nil {
				x.guests[host] = map[string]bool{}
			}
			x.guests[host][id] = true
		} else {
			x.direct[t] = true
		}
	}
	return x
}

func (x planSelection) includes(id, group string) bool {
	return x.direct["all"] || x.direct["agent:"+id] || x.direct["group:"+group]
}

func (x planSelection) hasVM(p *plan, v vmRow, group string) bool {
	if p.Kind != proto.KindVM {
		return x.guests[v.AgentID][v.ID] || x.guests[v.AgentID]["*"]
	}
	if !x.includes(v.AgentID, group) {
		return false
	}
	for _, name := range p.Paths {
		if strings.EqualFold(name, v.Name) {
			return true
		}
	}
	return len(p.Paths) == 0
}

func (p *plan) counts(list []agentRow) (int, int) {
	x := p.selection()
	agents, guests := 0, 0
	for _, a := range list {
		if p.Kind != proto.KindVM && x.includes(a.ID, a.Group) {
			agents++
		}
		for _, v := range a.VMs {
			if x.hasVM(p, v, a.Group) {
				guests++
			}
		}
	}
	return agents, guests
}

// One host can receive two independent jobs for a plan: its own image
// and a checkpoint backup of its selected guests.
type planRun struct {
	agent  string
	guests bool
}

func (s *Server) planRuns(p *plan, scheduled bool) []planRun {
	x := p.selection()
	var cutoff int64
	if scheduled {
		if days := s.settingInt("skip_offline_days", 30); days > 0 {
			cutoff = now() - int64(days)*86400
		}
	}
	rows, err := s.db.Query(`SELECT id,grp,last_seen,proxy<>'' FROM agents WHERE removed=0 AND imported=0 ORDER BY id`)
	if err != nil {
		return nil
	}
	defer rows.Close()
	var out []planRun
	for rows.Next() {
		var id, group string
		var seen int64
		var vmware bool
		if rows.Scan(&id, &group, &seen, &vmware) != nil {
			continue
		}
		// a VMware host has only VMs: file and image plans leave it out
		if x.includes(id, group) && (seen >= cutoff || x.direct["agent:"+id]) && (!vmware || p.Kind == proto.KindVM) {
			out = append(out, planRun{id, p.Kind == proto.KindVM})
		}
		if len(x.guests[id]) > 0 {
			out = append(out, planRun{id, true})
		}
	}
	return out
}

func (s *Server) queuePlan(p *plan, by string, scheduled bool) int {
	n := 0
	for _, run := range s.planRuns(p, scheduled) {
		params := proto.BackupParams{PlanID: p.ID, Kind: p.Kind}
		if run.guests {
			params.Kind = proto.KindVM
		}
		if _, err := s.enqueue(run.agent, p.ID, proto.JobBackup, params, by); err == nil {
			n++
		}
	}
	return n
}

// An empty name list means *all* VMs to Hyper-V. Only an explicit wildcard
// may produce that request. Fail closed on missing IDs and ambiguous names.
func (s *Server) guestNames(p *plan, host string) ([]string, error) {
	selected := p.selection().guests[host]
	if selected["*"] {
		return nil, nil
	}
	if len(selected) == 0 {
		return nil, fmt.Errorf("Keine VMs für diesen Host im Plan")
	}
	rows, err := s.db.Query(`SELECT id,name FROM vms WHERE agent_id=? AND gone=0 ORDER BY id`, host)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var names, all []string
	for rows.Next() {
		var id, name string
		if err := rows.Scan(&id, &name); err != nil {
			return nil, err
		}
		all = append(all, name)
		if selected[id] {
			if name == "" || strings.TrimSpace(name) != name {
				return nil, fmt.Errorf("Ungültiger VM-Name %q", name)
			}
			names = append(names, name)
		}
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	if len(names) != len(selected) {
		return nil, fmt.Errorf("Eine ausgewählte VM fehlt auf dem Host. Bitte Backup-Plan prüfen.")
	}
	for _, name := range names {
		matches := 0
		for _, candidate := range all {
			if strings.EqualFold(name, candidate) {
				matches++
			}
		}
		if matches != 1 {
			return nil, fmt.Errorf("VM-Name %q ist auf diesem Host nicht eindeutig", name)
		}
	}
	return names, nil
}
