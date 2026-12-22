package server

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"sync"

	"bastion/internal/proto"
)

// Clone detection. An agent identity belongs to one machine. A restored
// image on other hardware, or a copied VM, starts with the identity of the
// original. Without detection both would poll as the same agent and jobs,
// backups and restore records would land on whichever asks first.
//
// Agents send the hardware identity (SMBIOS UUID and serial number) with
// every poll:
//   - same identity, or the first one: normal operation
//   - a different machine while the original is active (it reported in the
//     last cloneWindow): the newcomer is a clone and gets its own identity
//   - a different machine while the original is silent: the machine moved
//     to new hardware (restore after a hardware failure); it keeps the
//     identity and the change is logged
//
// Older agents send no hardware identity: a newcomer with entirely
// different network cards while the original (with a known identity) is
// active gets an agent update first, and then its own identity.

const cloneWindow = 10 * 60 // seconds: the original counts as running

var machineMu sync.Mutex

// checkMachine runs before a poll is recorded. It returns true when it has
// answered the poll itself (the poll came from a clone).
func (s *Server) checkMachine(w http.ResponseWriter, agentID string, info *proto.AgentInfo) bool {
	machineMu.Lock()
	defer machineMu.Unlock()
	var known, macs, host, hwJSON string
	var seen int64
	if s.db.QueryRow(`SELECT COALESCE(machine_id,''),COALESCE(macs,'[]'),last_seen,hostname,COALESCE(hardware,'') FROM agents WHERE id=?`, agentID).
		Scan(&known, &macs, &seen, &host, &hwJSON) != nil {
		return false
	}
	switch {
	case info.MachineID == "":
		var stored []string
		json.Unmarshal([]byte(macs), &stored)
		if known != "" && now()-seen < 120 && disjointMACs(stored, info.MACs) {
			s.answerOldClone(w, agentID, host, info)
			return true
		}
		return false
	case known == info.MachineID:
	case known == "":
		s.db.Exec(`UPDATE agents SET machine_id=? WHERE id=?`, info.MachineID, agentID)
	case now()-seen < cloneWindow:
		newID, ok := s.splitClone(w, agentID, host, info)
		if ok {
			s.noteFirstBoot(agentID, newID, info, true)
		}
		return true
	default:
		s.db.Exec(`UPDATE agents SET machine_id=? WHERE id=?`, info.MachineID, agentID)
		var old proto.Hardware
		json.Unmarshal([]byte(hwJSON), &old)
		s.audit("-", "hardware_changed", fmt.Sprintf("%s (%s) läuft jetzt auf anderer Hardware: %s → %s",
			host, agentID, orUnknown(hardwareLine(&old)), orUnknown(hardwareLine(info.Hardware))))
		s.noteFirstBoot(agentID, agentID, info, true)
		return false
	}
	s.noteFirstBoot(agentID, agentID, info, false)
	return false
}

func orUnknown(s string) string {
	if s == "" {
		return "unbekannt"
	}
	return s
}

// disjointMACs: both lists known and no network card in common.
func disjointMACs(a, b []string) bool {
	norm := func(list []string) map[string]bool {
		m := map[string]bool{}
		for _, x := range list {
			if hw, err := net.ParseMAC(x); err == nil {
				m[hw.String()] = true
			}
		}
		return m
	}
	ma, mb := norm(a), norm(b)
	if len(ma) == 0 || len(mb) == 0 {
		return false
	}
	for m := range mb {
		if ma[m] {
			return false
		}
	}
	return true
}

// maxClonesPerDay limits the new identities one agent can cause.
const maxClonesPerDay = 100

// splitClone gives the clone its own identity. Asking again (the agent could
// not save it) renews the secret of the same new agent instead of creating
// another one.
func (s *Server) splitClone(w http.ResponseWriter, origID, host string, info *proto.AgentInfo) (string, bool) {
	secret := randToken(32)
	var id string
	s.db.QueryRow(`SELECT id FROM agents WHERE clone_of=? AND machine_id=? AND removed=0`, origID, info.MachineID).Scan(&id)
	if id != "" {
		s.db.Exec(`UPDATE agents SET secret_hash=? WHERE id=?`, sha(secret), id)
	} else {
		// A cloned PC image shows up on many machines at once, but a single
		// agent must not create identities without end.
		var recent int
		s.db.QueryRow(`SELECT COUNT(*) FROM agents WHERE clone_of=? AND enrolled>?`, origID, now()-86400).Scan(&recent)
		if recent >= maxClonesPerDay {
			s.log.Printf("Klon von %s (%s) abgelehnt: %d neue Klone in 24 Stunden", host, origID, recent)
			httpErr(w, 429, "zu viele Klone von %s an einem Tag, Agent auf diesem Rechner neu installieren", host)
			return "", false
		}
		id = hex.EncodeToString(random(8))
		hw := ""
		if info.Hardware != nil {
			hw = jsonStr(info.Hardware)
		}
		if _, err := s.db.Exec(`INSERT INTO agents(id,hostname,os,os_version,arch,version,ips,macs,secret_hash,enrolled,last_seen,machine_id,clone_of,hardware)
			VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)`, id, info.Hostname, info.OS, info.OSVersion, info.Arch, info.Version, jsonStr(info.IPs), jsonStr(info.MACs),
			sha(secret), now(), now(), info.MachineID, origID, hw); err != nil {
			httpErr(w, 500, "Klon konnte nicht angemeldet werden: %v", err)
			return "", false
		}
		s.audit("-", "agent_clone", fmt.Sprintf("%s (%s) meldete sich mit der Identität von %s (%s), das gleichzeitig läuft – als eigener Agent %s angemeldet. Hardware: %s",
			info.Hostname, firstIP(info.IPs), host, origID, id, orUnknown(hardwareLine(info.Hardware))))
		s.publish("enrolled", nil)
	}
	reason := fmt.Sprintf("Anderer Rechner mit der Agent-Identität von %s erkannt", host)
	b, _ := json.Marshal(proto.IdentityParams{AgentID: id, Secret: secret, CloneOf: origID, Reason: reason})
	writeJSON(w, proto.Job{Type: proto.JobIdentity, Params: b})
	return id, true
}

func firstIP(ips []string) string {
	if len(ips) == 0 {
		return "?"
	}
	return ips[0]
}

// answerOldClone keeps jobs away from a clone whose agent sends no hardware
// identity: it gets an agent update (afterwards it reports the identity and
// is split off), or, without an update, a refusal.
func (s *Server) answerOldClone(w http.ResponseWriter, origID, host string, info *proto.AgentInfo) {
	var last int64
	s.db.QueryRow(`SELECT COALESCE(clone_seen,0) FROM agents WHERE id=?`, origID).Scan(&last)
	s.db.Exec(`UPDATE agents SET clone_seen=?,clone_info=? WHERE id=?`, now(),
		jsonStr(map[string]any{"hostname": info.Hostname, "ips": info.IPs, "macs": info.MACs, "version": info.Version}), origID)
	if now()-last > 3600 {
		s.audit("-", "agent_clone", fmt.Sprintf("Zweiter Rechner (%s, andere Netzwerkkarten, Agent %s) mit der Identität von %s (%s) – erhält keine Aufträge",
			firstIP(info.IPs), info.Version, host, origID))
	}
	b, ok := agentBinaryFor(info.OS, info.Arch)
	if !ok || b.Version == "" || b.Version == info.Version {
		httpErr(w, 409, "Klon von %s erkannt: dieser Rechner erhält keine Aufträge. Agent neu installieren.", host)
		return
	}
	params := proto.UpdateParams{Version: b.Version, Path: "/api/agent/download/" + b.Path, SHA256: b.SHA256, Signature: b.Signature}
	res, err := s.db.Exec(`INSERT INTO jobs(agent_id,type,status,params,created,started,updated,created_by,message) VALUES(?,?,'running',?,?,?,?,?,?)`,
		origID, proto.JobUpdate, jsonStr(params), now(), now(), now(), cloneUpdater, "Update für einen Klon (danach eigene Identität)")
	if err != nil {
		httpErr(w, 409, "Klon von %s erkannt", host)
		return
	}
	id, _ := res.LastInsertId()
	s.publishJob(id)
	writeJSON(w, proto.Job{ID: id, Type: proto.JobUpdate, Params: []byte(jsonStr(params))})
}

// cloneUpdater marks update jobs handed to a clone: the original's polls
// must not close them as forgotten.
const cloneUpdater = "Klon-Erkennung"

// noteFirstBoot completes the record of an image restore with what the
// restored system reports on its first start. With the note of the rescue
// system the job is known; without it (older media) a restore of this
// machine's backup in the last 7 days is assumed when guess is set.
func (s *Server) noteFirstBoot(origID, agentID string, info *proto.AgentInfo, guess bool) {
	var job int64
	if m := info.Restored; m != nil {
		// sent with every poll for a while: recorded once
		var snapAgent, cloneOf string
		s.db.QueryRow(`SELECT COALESCE(s.agent_id,'') FROM jobs j LEFT JOIN snapshots s ON s.id=COALESCE(NULLIF(j.snapshot_id,''),json_extract(j.params,'$.snapshot_id'))
			WHERE j.id=? AND j.type IN ('restore_image','restore_vm') AND j.status='success'`, m.JobID).Scan(&snapAgent)
		// after the split the clone reports with its own identity
		s.db.QueryRow(`SELECT COALESCE(clone_of,'') FROM agents WHERE id=?`, origID).Scan(&cloneOf)
		if snapAgent == "" || (snapAgent != origID && snapAgent != cloneOf) {
			return // not (yet) a successful restore of this machine's backup
		}
		job, guess = m.JobID, false
	} else if guess {
		s.db.QueryRow(`SELECT j.id FROM jobs j JOIN snapshots s ON s.id=COALESCE(NULLIF(j.snapshot_id,''),json_extract(j.params,'$.snapshot_id'))
			WHERE s.agent_id=? AND j.type IN ('restore_image','restore_vm') AND j.status='success' AND j.finished>?
			AND j.id NOT IN (SELECT job_id FROM restores WHERE report LIKE '%"first_boot"%') ORDER BY j.finished DESC LIMIT 1`, origID, now()-7*86400).Scan(&job)
	}
	if job == 0 {
		return
	}
	recs := s.restoreRecords("WHERE job_id=?", []any{job}, 1)
	if len(recs) == 0 {
		// restored before restore records existed, or a result without report
		var typ, msg string
		s.db.QueryRow(`SELECT type,message FROM jobs WHERE id=?`, job).Scan(&typ, &msg)
		s.recordRestore(job, typ, proto.JobResult{Success: true, Message: msg})
		if recs = s.restoreRecords("WHERE job_id=?", []any{job}, 1); len(recs) == 0 {
			return
		}
	}
	rp := recs[0].Report
	if rp == nil || rp.FirstBoot != nil {
		return
	}
	rp.FirstBoot = &proto.FirstBoot{Time: now(), AgentID: agentID, Hostname: info.Hostname, Software: "Bastion-Agent " + info.Version,
		Environment: info.OSVersion, Hardware: info.Hardware, Guessed: guess}
	if rp.Hardware == nil && info.Hardware != nil {
		rp.Hardware = info.Hardware
	}
	s.db.Exec(`UPDATE restores SET report=? WHERE job_id=?`, jsonStr(rp), job)
	note := ""
	if guess {
		note = " (zugeordnet, weil der Rechner kurz nach der Wiederherstellung als Klon auftauchte)"
	}
	s.audit("-", "restore_first_boot", fmt.Sprintf("Auftrag %d: wiederhergestelltes System gestartet auf %s%s", job, orUnknown(hardwareLine(info.Hardware)), note))
	s.updateRestored(agentID, info)
}

// updateRestored brings the agent of a restored system to the current
// version if agents are updated automatically: an older backup brings its
// older agent back, and the update after a server update has passed it by.
func (s *Server) updateRestored(agentID string, info *proto.AgentInfo) {
	if s.setting("auto_update_agents", "") != "1" || info.Version == "" {
		return
	}
	b, ok := agentBinaryFor(info.OS, info.Arch)
	if !ok || b.Version == "" || b.Version == info.Version {
		return
	}
	var pending int
	s.db.QueryRow(`SELECT COUNT(*) FROM jobs WHERE agent_id=? AND type=? AND status IN ('queued','running')`, agentID, proto.JobUpdate).Scan(&pending)
	if pending > 0 {
		return
	}
	s.enqueue(agentID, 0, proto.JobUpdate, proto.UpdateParams{
		Version: b.Version, Path: "/api/agent/download/" + b.Path, SHA256: b.SHA256, Signature: b.Signature}, "Erster Start")
}

// cloneInfo for the agent page: the original this agent was split from,
// the clones split from it, and a second machine with an older agent that
// polls with its identity.
func (s *Server) cloneInfo(id string) map[string]any {
	res := map[string]any{}
	var origID, cloneInfo string
	var cloneSeen int64
	s.db.QueryRow(`SELECT COALESCE(clone_of,''),COALESCE(clone_seen,0),COALESCE(clone_info,'') FROM agents WHERE id=?`, id).Scan(&origID, &cloneSeen, &cloneInfo)
	if origID != "" {
		var host string
		s.db.QueryRow(`SELECT hostname FROM agents WHERE id=?`, origID).Scan(&host)
		res["clone_of"] = map[string]string{"id": origID, "hostname": host}
	}
	if now()-cloneSeen < 86400 {
		var other map[string]any
		json.Unmarshal([]byte(cloneInfo), &other)
		res["unsplit"] = map[string]any{"seen": cloneSeen, "info": other}
	}
	rows, err := s.db.Query(`SELECT id,hostname,enrolled,COALESCE(hardware,'') FROM agents WHERE clone_of=? AND removed=0 ORDER BY enrolled`, id)
	if err == nil {
		var list []map[string]any
		for rows.Next() {
			var cid, host, hw string
			var enrolled int64
			rows.Scan(&cid, &host, &enrolled, &hw)
			var h proto.Hardware
			json.Unmarshal([]byte(hw), &h)
			list = append(list, map[string]any{"id": cid, "hostname": host, "enrolled": enrolled, "hardware": hardwareLine(&h)})
		}
		rows.Close()
		if list != nil {
			res["clones"] = list
		}
	}
	if len(res) == 0 {
		return nil
	}
	return res
}

// handleGuestIdentity gives the system restored from an image into a new VM
// an agent identity of its own. The rescue system in the VM asks for it
// while writing the image and puts it into the agent configuration in place
// of the original's: the VM starts as its own machine (a clone of the
// original) and reports its first start. Only the rescue system of this job
// may ask; asking again renews the secret of the same agent.
func (s *Server) handleGuestIdentity(w http.ResponseWriter, r *http.Request, p *principal) {
	var job int64
	fmt.Sscan(r.PathValue("id"), &job)
	if !p.restore() || !p.ImageGuest || p.RestoreJob != job {
		httpErr(w, 403, "nur für das Rettungssystem dieser Wiederherstellung")
		return
	}
	var typ string
	s.db.QueryRow(`SELECT type FROM jobs WHERE id=?`, job).Scan(&typ)
	if typ != proto.JobRestoreVM {
		// a boot test VM is deleted afterwards and has no network
		httpErr(w, 409, "keine Wiederherstellung als VM")
		return
	}
	snap, err := s.loadSnapshot(p.RestoreSnap)
	if err != nil {
		httpErr(w, 404, "%v", err)
		return
	}
	var mode string
	if err := s.db.QueryRow(`SELECT COALESCE(json_extract(params,'$.restore_mode'),'') FROM jobs WHERE id=? AND status='running' AND cancel=0`, job).Scan(&mode); err != nil {
		httpErr(w, 409, "Wiederherstellung nicht aktiv")
		return
	}
	switch mode {
	case "test":
		// Existing media remove agent.json when the identity response is empty.
		writeJSON(w, proto.IdentityParams{})
		return
	case "replace":
		s.stageReplacement(w, job, snap)
		return
	case "", "new":
	default:
		httpErr(w, 409, "Unbekannter Modus")
		return
	}
	var origHost, origOS, origArch, vm, host string
	s.db.QueryRow(`SELECT hostname,os,arch FROM agents WHERE id=?`, snap.AgentID).Scan(&origHost, &origOS, &origArch)
	s.db.QueryRow(`SELECT COALESCE(json_extract(j.params,'$.name'),''),COALESCE(a.hostname,'') FROM jobs j LEFT JOIN agents a ON a.id=j.agent_id WHERE j.id=?`, job).Scan(&vm, &host)
	name := snap.Hostname
	if name == "" {
		name = origHost
	}
	if origOS == "" {
		origOS = snap.OS
	}
	secret := randToken(32)
	machineMu.Lock()
	defer machineMu.Unlock()
	var id string
	s.db.QueryRow(`SELECT id FROM agents WHERE restore_job=? AND removed=0`, job).Scan(&id)
	if id != "" {
		s.db.Exec(`UPDATE agents SET secret_hash=? WHERE id=?`, sha(secret), id)
	} else {
		id = hex.EncodeToString(random(8))
		if _, err := s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,clone_of,restore_job) VALUES(?,?,?,?,?,?,?,?)`,
			id, name, origOS, origArch, sha(secret), now(), snap.AgentID, job); err != nil {
			httpErr(w, 500, "%v", err)
			return
		}
		s.audit("-", "agent_clone", fmt.Sprintf("Auftrag %d: VM %s auf %s aus dem Backup von %s (%s) wird als eigener Agent %s angemeldet",
			job, orUnknown(vm), orUnknown(host), orUnknown(name), snap.AgentID, id))
		s.publish("enrolled", nil)
	}
	writeJSON(w, proto.IdentityParams{AgentID: id, Secret: secret, CloneOf: snap.AgentID,
		Reason: fmt.Sprintf("Wiederherstellung als VM (Auftrag %d)", job)})
}
