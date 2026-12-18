package server

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net/http"
	"path"
	"strings"
	"time"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

// handleImport takes image backups over from another product (Acronis):
// a Windows agent attaches the VHDX files the old product converted its
// backups to and stores them as an image backup of the machine. A machine
// without a Bastion agent yet gets a placeholder entry; when the agent is
// installed later, the enrollment offers to take the backups over.
func (s *Server) handleImport(w http.ResponseWriter, r *http.Request, u *user) {
	var req struct {
		AgentID  string   `json:"agent_id"`  // reads the files
		Files    []string `json:"files"`     // paths on that agent
		Target   string   `json:"target"`    // existing machine, or "" for a new entry
		Hostname string   `json:"hostname"`  // name of the new entry ("" = from the image)
		NewEntry bool     `json:"new_entry"` // a new entry even if earlier backups of the archive went elsewhere
		Time     int64    `json:"time"`      // time of the original backup (0: from the archive)
		Source   string   `json:"source"`    // "Acronis"
		// an Acronis archive read through the Acronis agent instead of files
		Archive         string `json:"archive"`
		ShareUser       string `json:"share_user"`
		SharePassword   string `json:"share_password"`
		ArchivePassword string `json:"archive_password"`
		BackupID        string `json:"backup_id"` // "" = the newest
		SourceID        int64  `json:"source_id"` // Acronis source with the credentials
		// then restore the imported backup as a new VM on a Hyper-V or Proxmox host
		ThenVM *proto.ImportVM `json:"then_vm"`
	}
	if err := readJSON(r, &req); err != nil {
		httpErr(w, 400, "ungültige Anfrage")
		return
	}
	var files []string
	for _, f := range req.Files {
		f = strings.Trim(strings.TrimSpace(f), `"`)
		if f == "" {
			continue
		}
		if ext := strings.ToLower(path.Ext(strings.ReplaceAll(f, `\`, "/"))); ext != ".vhdx" && ext != ".vhd" {
			httpErr(w, 400, "%s: nur VHDX- oder VHD-Dateien (Acronis: Backup vorher in eine VM bzw. VHDX konvertieren)", f)
			return
		}
		files = append(files, f)
	}
	req.Archive = strings.Trim(strings.TrimSpace(req.Archive), `"`)
	if req.SourceID != 0 {
		// picked from the catalog of a source: its agent reads it
		agent, err := s.acronisSourceOf(req.SourceID, req.Archive)
		if err != nil {
			httpErr(w, 400, "%v", err)
			return
		}
		if req.AgentID == "" {
			req.AgentID = agent
		}
		var dup int64
		s.db.QueryRow(`SELECT id FROM jobs WHERE type=? AND lower(json_extract(params,'$.archive'))=lower(?) AND COALESCE(json_extract(params,'$.backup_id'),'')=?
 AND status IN ('queued','running','success') AND (status<>'success' OR snapshot_id IN (SELECT id FROM snapshots WHERE deleted=0)) LIMIT 1`, proto.JobImport, req.Archive, req.BackupID).Scan(&dup)
		if dup != 0 && req.BackupID != "" {
			httpErr(w, 409, "dieses Backup wurde schon importiert oder wird gerade importiert (Auftrag %d)", dup)
			return
		}
	}
	if req.Archive != "" {
		if ext := strings.ToLower(path.Ext(strings.ReplaceAll(req.Archive, `\`, "/"))); req.SourceID == 0 && ext != ".tibx" && ext != ".tib" {
			httpErr(w, 400, "%s: Pfad zu einer Acronis-Archivdatei (.tibx oder .tib) angeben", req.Archive)
			return
		}
		if len(files) > 0 {
			httpErr(w, 400, "entweder ein Acronis-Archiv oder VHDX-Dateien angeben")
			return
		}
	} else if len(files) == 0 {
		httpErr(w, 400, "keine Image-Datei angegeben")
		return
	}
	var osName string
	var removed, imported int64
	if err := s.db.QueryRow(`SELECT COALESCE(os,''),removed,imported FROM agents WHERE id=?`, req.AgentID).Scan(&osName, &removed, &imported); err != nil || removed > 0 || imported > 0 {
		httpErr(w, 400, "Agent für den Import nicht gefunden")
		return
	}
	if osName != "windows" {
		httpErr(w, 400, "Der Import braucht einen Windows-Agent (er bindet die VHDX-Dateien ein)")
		return
	}
	switch {
	case req.Time > now()+86400:
		req.Time = now()
	case req.Time <= 0 && req.Archive != "":
		req.Time = 0 // the agent reports the time of the backup
	case req.Time <= 0:
		req.Time = now()
	}
	if req.Source == "" {
		req.Source = "Acronis"
	}
	if req.ThenVM != nil {
		// checked now, so a wrong choice shows before the long import
		vr := vmRestoreReq{AgentID: req.ThenVM.AgentID, RestoreOptions: req.ThenVM.RestoreOptions}
		if _, err := s.checkVMRestore(&vr, true); err != nil {
			httpErr(w, 400, "Neue VM: %v", err)
			return
		}
		req.ThenVM.RestoreOptions = vr.RestoreOptions
	}
	target := req.Target
	if target == "" && req.Archive != "" && req.Hostname == "" && !req.NewEntry {
		target = s.acronisImportTarget(req.Archive) // further backups of the same machine
	}
	if target != "" {
		if err := s.db.QueryRow(`SELECT id FROM agents WHERE id=? AND removed=0`, target).Scan(&target); err != nil {
			httpErr(w, 400, "Zielmaschine nicht gefunden")
			return
		}
	} else {
		target = hex.EncodeToString(random(8))
		// the secret is never handed out: nobody can log in as the entry
		if _, err := s.db.Exec(`INSERT INTO agents(id,hostname,os,arch,secret_hash,enrolled,imported) VALUES(?,?,?,?,?,?,1)`,
			target, strings.TrimSpace(req.Hostname), "windows", "amd64", sha(randToken(32)), now()); err != nil {
			httpErr(w, 500, "%v", err)
			return
		}
		s.publish("enrolled", nil)
	}
	id, err := s.enqueue(req.AgentID, 0, proto.JobImport, proto.ImportParams{Files: files, TargetAgent: target, Time: req.Time, Source: req.Source,
		Archive: req.Archive, ShareUser: strings.TrimSpace(req.ShareUser), SharePassword: req.SharePassword, ArchivePassword: req.ArchivePassword,
		BackupID: req.BackupID, SourceID: req.SourceID, ThenVM: req.ThenVM}, u.Name)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	what, when := strings.Join(files, ", "), "aus dem Archiv"
	if req.Archive != "" {
		what = req.Archive
	}
	if req.Time > 0 {
		when = "vom " + time.Unix(req.Time, 0).Format("02.01.2006 15:04")
	}
	then := ""
	if req.ThenVM != nil {
		then = ", danach als neue VM " + req.ThenVM.Name
	}
	s.audit(u.Name, "import", fmt.Sprintf("Auftrag %d: %s-Backup %s importieren (%s) nach %s%s", id, req.Source, when, what, target, then))
	writeJSON(w, map[string]any{"job_id": id, "target": target})
}

// importedSnapshot completes a snapshot posted by an import job: owner,
// time and origin come from the job, not from the agent that read it.
func (s *Server) importedSnapshot(snap *repo.Snapshot, params string) {
	var ip proto.ImportParams
	json.Unmarshal([]byte(params), &ip)
	snap.AgentID, snap.PlanID, snap.Kind = ip.TargetAgent, 0, "image"
	if ip.Time > 0 {
		snap.Time = time.Unix(ip.Time, 0).UTC()
	} else if snap.Time.Year() < 2000 || snap.Time.Unix() > now()+86400 {
		snap.Time = time.Now().UTC() // the archive named no usable time
	}
	snap.Imported = ip.Source
	snap.Parent = ""
	var host string
	var imported int
	s.db.QueryRow(`SELECT hostname,imported FROM agents WHERE id=?`, ip.TargetAgent).Scan(&host, &imported)
	switch {
	case imported != 0 && host == "" && snap.Hostname != "":
		// an entry imported before under the same name takes the backup:
		// Acronis moves archives between folders and plans
		var earlier string
		s.db.QueryRow(`SELECT a.id FROM agents a WHERE a.imported=1 AND a.removed=0 AND a.id<>? AND lower(a.hostname)=lower(?)
 AND EXISTS(SELECT 1 FROM snapshots x WHERE x.agent_id=a.id AND x.deleted=0) ORDER BY a.enrolled LIMIT 1`, ip.TargetAgent, snap.Hostname).Scan(&earlier)
		var own int
		s.db.QueryRow(`SELECT COUNT(*) FROM snapshots WHERE agent_id=?`, ip.TargetAgent).Scan(&own)
		if earlier != "" && own == 0 {
			s.db.Exec(`UPDATE jobs SET params=json_set(params,'$.target_agent',?) WHERE type=? AND json_extract(params,'$.target_agent')=?`, earlier, proto.JobImport, ip.TargetAgent)
			s.db.Exec(`DELETE FROM agents WHERE id=? AND imported=1`, ip.TargetAgent)
			s.publish("enrolled", nil)
			snap.AgentID = earlier
			break
		}
		// a new entry without a name gets the one from the image
		s.db.Exec(`UPDATE agents SET hostname=? WHERE id=? AND hostname=''`, snap.Hostname, ip.TargetAgent)
	case host != "":
		snap.Hostname = host
	}
	if imported != 0 && snap.OSVersion != "" {
		s.db.Exec(`UPDATE agents SET os_version=?, layout=? WHERE id=?`, snap.OSVersion, jsonStr(snap.Layout), snap.AgentID)
	}
}

// importSecrets are removed from import jobs once they ended.
var importSecrets = []string{"share_password", "archive_password"}

func (s *Server) scrubImportSecrets() {
	s.db.Exec(`UPDATE jobs SET params=json_remove(params,'$.share_password','$.archive_password')
		WHERE type IN (?,?) AND status NOT IN ('queued','running') AND (json_extract(params,'$.share_password') IS NOT NULL OR json_extract(params,'$.archive_password') IS NOT NULL)`, proto.JobImport, proto.JobAcronisScan)
}

// restoreAfterImport starts the VM restore an import job asked for, once
// its backup is stored. Problems end up in the log of the import job.
func (s *Server) restoreAfterImport(jobID int64, snapID string) {
	var params, by string
	if s.db.QueryRow(`SELECT params,COALESCE(created_by,'') FROM jobs WHERE id=?`, jobID).Scan(&params, &by) != nil {
		return
	}
	var ip proto.ImportParams
	if json.Unmarshal([]byte(params), &ip) != nil || ip.ThenVM == nil {
		return
	}
	fail := func(err error) {
		s.appendLog(jobID, []string{"Neue VM konnte nicht angelegt werden: " + err.Error() + " – das importierte Backup ist gespeichert und kann von Hand wiederhergestellt werden."})
		s.publishJob(jobID)
	}
	snap, err := s.loadSnapshot(snapID)
	if err != nil {
		fail(err)
		return
	}
	if by == "" {
		by = "Import"
	}
	jid, err := s.startVMRestore(snap, vmRestoreReq{AgentID: ip.ThenVM.AgentID, RestoreOptions: ip.ThenVM.RestoreOptions}, by)
	if err != nil {
		fail(err)
		return
	}
	s.db.Exec(`UPDATE jobs SET params=json_set(params,'$.vm_job',?) WHERE id=?`, jid, jobID)
	s.appendLog(jobID, []string{fmt.Sprintf("Neue VM %s wird angelegt: Auftrag %d", ip.ThenVM.Name, jid)})
	s.publishJob(jobID)
}
