package server

import (
	"database/sql"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"

	"bastion/internal/proto"
)

// Acronis sources are backup locations of an Acronis installation that is
// being replaced: a share (or folder) with the .tibx archives in whatever
// subfolders Acronis put them. A Windows machine with the Acronis agent and
// the Bastion agent searches it; the administrator then picks single
// archives and backups to import. The credentials are stored encrypted and
// only handed to the agent with the job, never stored with it.

const acronisSchema = `
CREATE TABLE IF NOT EXISTS acronis_sources(
  id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT, agent_id TEXT, username TEXT DEFAULT '',
  secret BLOB, archive_secret BLOB, catalog TEXT DEFAULT '', scanned INTEGER DEFAULT 0, scan_job INTEGER DEFAULT 0, created INTEGER);`

type acronisSource struct {
	ID                 int64                 `json:"id"`
	Name               string                `json:"name"`
	Path               string                `json:"path"`
	AgentID            string                `json:"agent_id"`
	AgentHost          string                `json:"agent_host"`
	AgentOnline        bool                  `json:"agent_online"`
	Username           string                `json:"username"`
	HasPassword        bool                  `json:"has_password"`
	HasArchivePassword bool                  `json:"has_archive_password"`
	Scanned            int64                 `json:"scanned"`
	ScanJob            int64                 `json:"scan_job"`
	ScanStatus         string                `json:"scan_status,omitempty"`
	ScanMessage        string                `json:"scan_message,omitempty"`
	Catalog            *proto.AcronisCatalog `json:"catalog,omitempty"`
}

// acronisImport is an import job of an archive, for the status in the
// catalog.
type acronisImport struct {
	JobID      int64  `json:"job_id"`
	Status     string `json:"status"`
	Message    string `json:"message"`
	Archive    string `json:"archive"`
	BackupID   string `json:"backup_id"`
	SnapshotID string `json:"snapshot_id"`
	Target     string `json:"target"`
	TargetHost string `json:"target_host"`
	Finished   int64  `json:"finished"`
	VMName     string `json:"vm_name,omitempty"` // restore as a new VM afterwards
	VMJob      int64  `json:"vm_job,omitempty"`
}

func (s *Server) handleAcronisSources(w http.ResponseWriter, r *http.Request, u *user) {
	rows, err := s.db.Query(`SELECT a.id,a.name,a.path,a.agent_id,COALESCE(g.hostname,''),COALESCE(g.last_seen,0)>?,a.username,length(COALESCE(a.secret,''))>0,
 length(COALESCE(a.archive_secret,''))>0,a.catalog,a.scanned,a.scan_job,COALESCE(j.status,''),COALESCE(j.message,'')
 FROM acronis_sources a LEFT JOIN agents g ON g.id=a.agent_id LEFT JOIN jobs j ON j.id=a.scan_job ORDER BY a.name COLLATE NOCASE`, now()-120)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	list := []acronisSource{}
	for rows.Next() {
		var a acronisSource
		var cat string
		rows.Scan(&a.ID, &a.Name, &a.Path, &a.AgentID, &a.AgentHost, &a.AgentOnline, &a.Username, &a.HasPassword, &a.HasArchivePassword, &cat,
			&a.Scanned, &a.ScanJob, &a.ScanStatus, &a.ScanMessage)
		if cat != "" {
			a.Catalog = &proto.AcronisCatalog{}
			json.Unmarshal([]byte(cat), a.Catalog)
		}
		list = append(list, a)
	}
	rows.Close()
	imports := []acronisImport{}
	rows, err = s.db.Query(`SELECT j.id,j.status,COALESCE(j.message,''),json_extract(j.params,'$.archive'),COALESCE(json_extract(j.params,'$.backup_id'),''),
 COALESCE(j.snapshot_id,''),COALESCE(json_extract(j.params,'$.target_agent'),''),COALESCE(g.hostname,''),COALESCE(j.finished,0),
 COALESCE(json_extract(j.params,'$.then_vm.name'),''),COALESCE(json_extract(j.params,'$.vm_job'),0)
 FROM jobs j LEFT JOIN agents g ON g.id=json_extract(j.params,'$.target_agent')
 WHERE j.type=? AND COALESCE(json_extract(j.params,'$.archive'),'')<>'' ORDER BY j.id`, proto.JobImport)
	if err == nil {
		for rows.Next() {
			var i acronisImport
			rows.Scan(&i.JobID, &i.Status, &i.Message, &i.Archive, &i.BackupID, &i.SnapshotID, &i.Target, &i.TargetHost, &i.Finished, &i.VMName, &i.VMJob)
			imports = append(imports, i)
		}
		rows.Close()
	}
	writeJSON(w, map[string]any{"sources": list, "imports": imports})
}

type acronisSourceReq struct {
	Name            string  `json:"name"`
	Path            string  `json:"path"`
	AgentID         string  `json:"agent_id"`
	Username        string  `json:"username"`
	Password        *string `json:"password"`         // nil or "" on update: keep
	ArchivePassword *string `json:"archive_password"` // nil or "" on update: keep
}

// validate checks the request; agent and path are required.
func (s *Server) validateAcronisSource(req *acronisSourceReq) error {
	req.Name, req.Path, req.Username = strings.TrimSpace(req.Name), strings.TrimRight(strings.Trim(strings.TrimSpace(req.Path), `"`), `\/`), strings.TrimSpace(req.Username)
	if len(req.Path) < 2 || !(strings.HasPrefix(req.Path, `\\`) || (len(req.Path) >= 2 && req.Path[1] == ':')) {
		return fmt.Errorf("Ordner als Freigabe (\\\\server\\freigabe\\ordner) oder lokalen Pfad (D:\\Acronis) angeben")
	}
	for _, p := range []*string{req.Password, req.ArchivePassword} {
		if strings.Contains(req.Username, ",") || (p != nil && strings.Contains(*p, ",")) {
			return fmt.Errorf("Benutzername und Passwörter dürfen kein Komma enthalten (Einschränkung von acrocmd)")
		}
	}
	var osName string
	var removed, imported int
	if err := s.db.QueryRow(`SELECT COALESCE(os,''),removed,imported FROM agents WHERE id=?`, req.AgentID).Scan(&osName, &removed, &imported); err != nil || removed > 0 || imported > 0 {
		return fmt.Errorf("lesenden Agent auswählen")
	}
	if osName != "windows" {
		return fmt.Errorf("der lesende Agent muss ein Windows-Rechner mit Acronis-Agent sein")
	}
	if req.Name == "" {
		req.Name = req.Path
	}
	return nil
}

func (s *Server) handleAcronisCreate(w http.ResponseWriter, r *http.Request, u *user) {
	var req acronisSourceReq
	if err := readJSON(r, &req); err != nil {
		httpErr(w, 400, "ungültige Anfrage")
		return
	}
	if err := s.validateAcronisSource(&req); err != nil {
		httpErr(w, 400, "%v", err)
		return
	}
	res, err := s.db.Exec(`INSERT INTO acronis_sources(name,path,agent_id,username,secret,archive_secret,created) VALUES(?,?,?,?,?,?,?)`,
		req.Name, req.Path, req.AgentID, req.Username, s.sealOpt(req.Password), s.sealOpt(req.ArchivePassword), now())
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	id, _ := res.LastInsertId()
	s.audit(u.Name, "acronis", fmt.Sprintf("Acronis-Quelle %q (%s) angelegt", req.Name, req.Path))
	// search it right away
	job, _ := s.scanAcronisSource(id, u.Name)
	writeJSON(w, map[string]any{"id": id, "job_id": job})
}

func (s *Server) handleAcronisUpdate(w http.ResponseWriter, r *http.Request, u *user) {
	var req acronisSourceReq
	if err := readJSON(r, &req); err != nil {
		httpErr(w, 400, "ungültige Anfrage")
		return
	}
	if err := s.validateAcronisSource(&req); err != nil {
		httpErr(w, 400, "%v", err)
		return
	}
	id := pathID(r)
	res, err := s.db.Exec(`UPDATE acronis_sources SET name=?,path=?,agent_id=?,username=? WHERE id=?`, req.Name, req.Path, req.AgentID, req.Username, id)
	if n, _ := res.RowsAffected(); err != nil || n == 0 {
		httpErr(w, 404, "Quelle nicht gefunden")
		return
	}
	if req.Password != nil && *req.Password != "" {
		s.db.Exec(`UPDATE acronis_sources SET secret=? WHERE id=?`, s.sealOpt(req.Password), id)
	}
	if req.Username == "" {
		s.db.Exec(`UPDATE acronis_sources SET secret=NULL WHERE id=?`, id)
	}
	if req.ArchivePassword != nil && *req.ArchivePassword != "" {
		s.db.Exec(`UPDATE acronis_sources SET archive_secret=? WHERE id=?`, s.sealOpt(req.ArchivePassword), id)
	}
	s.audit(u.Name, "acronis", fmt.Sprintf("Acronis-Quelle %q (%s) geändert", req.Name, req.Path))
	writeJSON(w, map[string]any{"ok": true})
}

func (s *Server) handleAcronisDelete(w http.ResponseWriter, r *http.Request, u *user) {
	var name string
	if s.db.QueryRow(`SELECT name FROM acronis_sources WHERE id=?`, pathID(r)).Scan(&name) != nil {
		httpErr(w, 404, "Quelle nicht gefunden")
		return
	}
	s.db.Exec(`DELETE FROM acronis_sources WHERE id=?`, pathID(r))
	s.audit(u.Name, "acronis", fmt.Sprintf("Acronis-Quelle %q entfernt (importierte Backups bleiben)", name))
	writeJSON(w, map[string]any{"ok": true})
}

func (s *Server) handleAcronisScan(w http.ResponseWriter, r *http.Request, u *user) {
	job, err := s.scanAcronisSource(pathID(r), u.Name)
	if err != nil {
		httpErr(w, 409, "%v", err)
		return
	}
	writeJSON(w, map[string]any{"job_id": job})
}

// scanAcronisSource queues the search of a source, once at a time.
func (s *Server) scanAcronisSource(id int64, by string) (int64, error) {
	var path, agent string
	var running int64
	if err := s.db.QueryRow(`SELECT a.path,a.agent_id,COALESCE((SELECT j.id FROM jobs j WHERE j.id=a.scan_job AND j.status IN ('queued','running')),0)
 FROM acronis_sources a WHERE a.id=?`, id).Scan(&path, &agent, &running); err != nil {
		return 0, fmt.Errorf("Quelle nicht gefunden")
	}
	if running != 0 {
		return 0, fmt.Errorf("die Quelle wird gerade durchsucht (Auftrag %d)", running)
	}
	job, err := s.enqueue(agent, 0, proto.JobAcronisScan, proto.AcronisScanParams{SourceID: id, Path: path}, by)
	if err != nil {
		return 0, err
	}
	s.db.Exec(`UPDATE acronis_sources SET scan_job=? WHERE id=?`, job, id)
	return job, nil
}

func (s *Server) sealOpt(p *string) []byte {
	if p == nil || *p == "" {
		return nil
	}
	return s.seal(*p)
}

// acronisSecrets adds the credentials of the job's source to the params
// handed to the agent. The stored job keeps none of them.
func (s *Server) acronisSecrets(params string) string {
	var m map[string]any
	if json.Unmarshal([]byte(params), &m) != nil {
		return params
	}
	sid, _ := m["source_id"].(float64)
	if sid == 0 {
		return params
	}
	var user string
	var secret, arc []byte
	if s.db.QueryRow(`SELECT username,secret,archive_secret FROM acronis_sources WHERE id=?`, int64(sid)).Scan(&user, &secret, &arc) != nil {
		return params
	}
	if user != "" {
		m["share_user"] = user
		if len(secret) > 0 {
			m["share_password"], _ = s.unseal(secret)
		}
	}
	if v, _ := m["archive_password"].(string); v == "" && len(arc) > 0 {
		m["archive_password"], _ = s.unseal(arc)
	}
	return jsonStr(m)
}

// storeAcronisCatalog keeps the result of a search with its source.
func (s *Server) storeAcronisCatalog(jobID int64, cat *proto.AcronisCatalog) {
	var params string
	if s.db.QueryRow(`SELECT params FROM jobs WHERE id=?`, jobID).Scan(&params) != nil {
		return
	}
	var p proto.AcronisScanParams
	json.Unmarshal([]byte(params), &p)
	s.db.Exec(`UPDATE acronis_sources SET catalog=?,scanned=? WHERE id=?`, jsonStr(cat), now(), p.SourceID)
}

// acronisImportTarget finds the machine an earlier import of the same
// archive went to, so all backups of one machine end up together.
func (s *Server) acronisImportTarget(archive string) string {
	var target string
	err := s.db.QueryRow(`SELECT json_extract(j.params,'$.target_agent') FROM jobs j JOIN agents g ON g.id=json_extract(j.params,'$.target_agent') AND g.removed=0
 WHERE j.type=? AND lower(json_extract(j.params,'$.archive'))=lower(?) AND j.status IN ('queued','running','success') ORDER BY j.id DESC LIMIT 1`,
		proto.JobImport, archive).Scan(&target)
	if err == sql.ErrNoRows {
		return ""
	}
	return target
}

// acronisSourceOf checks that an archive lies in a source and returns the
// reading agent of it.
func (s *Server) acronisSourceOf(id int64, archive string) (string, error) {
	var path, agent string
	if s.db.QueryRow(`SELECT path,agent_id FROM acronis_sources WHERE id=?`, id).Scan(&path, &agent) != nil {
		return "", fmt.Errorf("Acronis-Quelle nicht gefunden")
	}
	if !strings.HasPrefix(strings.ToLower(archive), strings.ToLower(path)+`\`) {
		return "", fmt.Errorf("%s liegt nicht in der Quelle %s", archive, path)
	}
	return agent, nil
}
