package server

import (
	"bytes"
	"embed"
	"encoding/json"
	"io/fs"
	"mime"
	"net/http"
	"regexp"
	"sort"
	"time"

	"bastion/internal/proto"
)

// The web UI in web/ is the build of a separate project and is replaced as a
// whole with every new build. The pages in webext/ (tests, Acronis import,
// agent rollout, rescue systems, clone notices) are plain modules beside it.
// They are added to index.html when it is served, so a new build keeps them.

//go:embed webext
var webextFS embed.FS

const webextTags = `<link rel="stylesheet" href="/ext/ext.css"><script type="module" src="/ext/main.js"></script></head>`

func webIndex(web fs.FS) []byte {
	page, err := fs.ReadFile(web, "index.html")
	if err != nil {
		return nil
	}
	return bytes.Replace(page, []byte("</head>"), []byte(webextTags), 1)
}

// The web UI names a job by its type in one place, a function like
// t=>names[t.type]||t.type. The title of the server goes first there.
var jobLabel = regexp.MustCompile(`=(\w+)=>([\w$]+)\[(\w+)\.type\]\|\|(\w+)\.type\b`)

// The build carries its own copy of the logo; the page uses favicon.svg.
var logoImage = regexp.MustCompile(`"data:image/svg\+xml,[^"]*aria-label='Bastion%20Backup'[^"]*"`)

// webScript returns the program of the web UI and its path.
func webScript(web fs.FS) (string, []byte) {
	names, _ := fs.Glob(web, "assets/index-*.js")
	if len(names) != 1 {
		return "", nil
	}
	js, err := fs.ReadFile(web, names[0])
	if err != nil {
		return "", nil
	}
	js = logoImage.ReplaceAll(js, []byte(`"/favicon.svg"`))
	return "/" + names[0], jobLabel.ReplaceAll(js, []byte("=$1=>$1.title||$2[$1.type]||$1.type"))
}

// On Windows, Go takes these types from the registry, where other programs
// change them; browsers run a script only with the right one.
func init() {
	mime.AddExtensionType(".js", "text/javascript; charset=utf-8")
	mime.AddExtensionType(".css", "text/css; charset=utf-8")
}

type testScope struct {
	Source    string    `json:"source"`
	Host      string    `json:"host"`
	VM        string    `json:"vm"`
	Name      string    `json:"name"`
	Available bool      `json:"available"`
	Rule      *bootRule `json:"rule"`
	Last      any       `json:"last"`
}

// handleBootTestList lists everything that can be tested, with its schedule
// and its latest test.
func (s *Server) handleBootTestList(w http.ResponseWriter, r *http.Request, u *user) {
	type key struct{ source, vm string }
	hosts := map[string]string{}
	rows, err := s.db.Query(`SELECT id,hostname FROM agents`)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	for rows.Next() {
		var id, host string
		rows.Scan(&id, &host)
		hosts[id] = host
	}
	rows.Close()

	list := map[key]*testScope{}
	add := func(source, vm, name string, available bool) {
		if hosts[source] == "" {
			return
		}
		list[key{source, vm}] = &testScope{Source: source, Host: hosts[source], VM: vm, Name: name, Available: available}
	}
	rows, err = s.db.Query(`SELECT DISTINCT agent_id,kind FROM snapshots WHERE deleted=0`)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	for rows.Next() {
		var id, kind string
		rows.Scan(&id, &kind)
		add(id, "@check-"+kind, hosts[id], true)
		if kind == "image" {
			add(id, proto.ImageTest, hosts[id], true)
		}
	}
	rows.Close()
	names := map[key]string{}
	for id, vms := range s.listVMs("") {
		for _, v := range vms {
			names[key{id, v.ID}] = v.Name
			if v.Backups > 0 {
				add(id, v.ID, v.Name, true)
			}
		}
	}

	rows, err = s.db.Query(`SELECT source,vm,target,storage,recovery_switch,weekday,clock FROM boot_rules`)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	for rows.Next() {
		var b bootRule
		rows.Scan(&b.Source, &b.VM, &b.Target, &b.Storage, &b.RecoverySwitch, &b.Day, &b.Clock)
		k := key{b.Source, b.VM}
		if list[k] == nil { // scheduled, but its backups are gone
			name := names[k]
			if name == "" {
				name = hosts[b.Source]
			}
			add(b.Source, b.VM, name, false)
		}
		if list[k] != nil {
			list[k].Rule = &b
		}
	}
	rows.Close()

	const latest = `SELECT MAX(id) FROM jobs WHERE type IN ('test_vm','verify') AND json_extract(params,'$.source')<>'' GROUP BY json_extract(params,'$.source'),json_extract(params,'$.vm')`
	byJob := map[int64]key{}
	rows, err = s.db.Query(`SELECT id,json_extract(params,'$.source'),COALESCE(json_extract(params,'$.vm'),'') FROM jobs WHERE id IN (` + latest + `)`)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	for rows.Next() {
		var id int64
		var k key
		rows.Scan(&id, &k.source, &k.vm)
		byJob[id] = k
	}
	rows.Close()
	for _, j := range s.queryJobs(`WHERE j.id IN (`+latest+`)`, nil, len(byJob)+1) {
		if t := list[byJob[j.ID]]; t != nil {
			t.Last = j
		}
	}

	out := make([]*testScope, 0, len(list))
	for _, t := range list {
		out = append(out, t)
	}
	sort.Slice(out, func(i, j int) bool {
		a, b := out[i], out[j]
		if a.Name != b.Name {
			return a.Name < b.Name
		}
		if a.VM != b.VM {
			return a.VM < b.VM
		}
		return a.Source < b.Source
	})
	writeJSON(w, map[string]any{"tests": out, "zone": time.Now().Format("MST")})
}

// handleIdentityNotices lists the agents that need a look: installed again on
// a known machine (its history can be taken over), recently split off as a
// clone, or polling with the identity of another machine. VMware hosts whose
// certificate waits for confirmation are listed as well.
func (s *Server) handleIdentityNotices(w http.ResponseWriter, r *http.Request, u *user) {
	out := []map[string]any{}
	rows, err := s.db.Query(`SELECT a.id,a.hostname,p.id,p.hostname,p.last_seen,
		(SELECT COUNT(*) FROM snapshots WHERE agent_id=p.id AND deleted=0)
		FROM agents a JOIN agents p ON p.id=a.replaces WHERE a.removed=0 ORDER BY a.hostname`)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	for rows.Next() {
		var id, host, oldID, oldHost string
		var seen, snaps int64
		rows.Scan(&id, &host, &oldID, &oldHost, &seen, &snaps)
		out = append(out, map[string]any{"kind": "replaces", "id": id, "hostname": host,
			"other": map[string]any{"id": oldID, "hostname": oldHost, "last_seen": seen, "snapshots": snaps}})
	}
	rows.Close()
	rows, err = s.db.Query(`SELECT a.id,a.hostname,a.enrolled,COALESCE(a.hardware,''),o.id,o.hostname
		FROM agents a JOIN agents o ON o.id=a.clone_of WHERE a.removed=0 AND a.enrolled>? ORDER BY a.enrolled DESC`, now()-7*86400)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	for rows.Next() {
		var id, host, hw, origID, origHost string
		var enrolled int64
		rows.Scan(&id, &host, &enrolled, &hw, &origID, &origHost)
		var parsed *proto.Hardware
		json.Unmarshal([]byte(hw), &parsed)
		out = append(out, map[string]any{"kind": "clone", "id": id, "hostname": host, "time": enrolled,
			"hardware": hardwareLine(parsed), "other": map[string]any{"id": origID, "hostname": origHost}})
	}
	rows.Close()
	rows, err = s.db.Query(`SELECT id,hostname,clone_seen,COALESCE(clone_info,'') FROM agents WHERE removed=0 AND clone_seen>? ORDER BY hostname`, now()-86400)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	for rows.Next() {
		var id, host, data string
		var seen int64
		rows.Scan(&id, &host, &seen, &data)
		var info struct {
			IPs []string `json:"ips"`
		}
		json.Unmarshal([]byte(data), &info)
		out = append(out, map[string]any{"kind": "unsplit", "id": id, "hostname": host, "time": seen, "ips": info.IPs})
	}
	rows.Close()
	rows, err = s.db.Query(`SELECT id,hostname,json_extract(remote,'$.host'),json_extract(remote,'$.unconfirmed') FROM agents
		WHERE removed=0 AND proxy<>'' AND COALESCE(json_extract(remote,'$.unconfirmed'),'')<>'' ORDER BY hostname`)
	if err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	for rows.Next() {
		var id, name, addr, fp string
		rows.Scan(&id, &name, &addr, &fp)
		out = append(out, map[string]any{"kind": "vmware_cert", "id": id, "hostname": name, "address": addr, "thumbprint": fp})
	}
	rows.Close()
	writeJSON(w, out)
}
