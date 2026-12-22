package server

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"log"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"bastion/internal/agent"
	"bastion/internal/client"
	"bastion/internal/hyperv"
	"bastion/internal/proto"
	"bastion/internal/vmware"
)

type fakeESX struct {
	*hyperv.MemoryHost
	thumbprint string
}

func (f fakeESX) About(context.Context) (string, error) {
	if f.thumbprint == "" {
		return "", vmware.ErrUnconfirmed
	}
	return "VMware ESXi 7.0.3 build-1 (Test)", nil
}
func (fakeESX) Seen() string { return "ab12" }

// TestVMwareProxyEndToEnd: a real agent becomes the proxy of a VMware host,
// which then shows up with its own VMs and gets VM backups of its own.
func TestVMwareProxyEndToEnd(t *testing.T) {
	if testing.Short() {
		t.Skip("Ende-zu-Ende-Test")
	}
	home := t.TempDir()
	t.Setenv("BASTION_HOME", home)
	s := testServer(t)
	ts := httptest.NewTLSServer(s.Handler())
	defer ts.Close()

	esx := hyperv.NewMemoryHost()
	disk := bytes.Repeat([]byte("vmware"), 500_000)
	esx.Add(hyperv.VM{ID: "564d2c7f-0001", Name: "web01", State: "Running", Generation: 2, Source: "vmware", OSType: "windows2019srvNext_64Guest",
		Disks: []hyperv.Disk{{Path: "[datastore1] web01/web01.vmdk", Controller: "SCSI", Slot: "scsi0:0", Size: int64(len(disk))}}},
		map[string][]byte{"[datastore1] web01/web01.vmdk": disk})
	var seenConn vmware.Conn
	old := agent.NewRemoteHost
	agent.NewRemoteHost = func(c vmware.Conn) agent.RemoteHost {
		seenConn = c
		if c.Thumbprint == "" && c.Password != "" {
			t.Error("Kennwort vor der Bestätigung des Zertifikats an den Proxy gegeben")
		}
		return fakeESX{esx, c.Thumbprint}
	}
	defer func() { agent.NewRemoteHost = old }()

	resp, code := enroll(t, s, s.createToken("t", "", 0, 0, 1), "hv01", nil)
	if code != 200 {
		t.Fatalf("Anmeldung: %d", code)
	}
	cfg := &agent.Config{Server: ts.URL, Fingerprint: client.Fingerprint(ts.Certificate().Raw),
		AgentID: resp.AgentID, Secret: resp.Secret, SigningKey: resp.SigningKey,
		VMHost: hyperv.NewMemoryHost(), VMTarget: hyperv.NewMemoryTarget("hyperv")}
	if err := agent.SaveConfig(cfg); err != nil {
		t.Fatal(err)
	}
	ctx, stop := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		agent.New(cfg, log.New(io.Discard, "", 0)).Run(ctx)
		close(done)
	}()
	defer func() {
		stop()
		select {
		case <-done:
		case <-time.After(10 * time.Second):
		}
	}()

	admin := &user{Name: "admin", Role: "admin"}
	b, _ := json.Marshal(map[string]any{"name": "esxi01", "host": "192.168.1.50", "user": "root", "password": "geheim1", "proxy": resp.AgentID})
	rec := httptest.NewRecorder()
	s.handleVMwareCreate(rec, httptest.NewRequest("POST", "/api/vmware", bytes.NewReader(b)), admin)
	var created struct {
		ID string `json:"id"`
	}
	json.Unmarshal(rec.Body.Bytes(), &created)
	if rec.Code != 200 || created.ID == "" {
		t.Fatalf("anlegen: %d %s", rec.Code, rec.Body)
	}
	waitFor := func(what string, cond func() bool) {
		t.Helper()
		for deadline := time.Now().Add(60 * time.Second); time.Now().Before(deadline); time.Sleep(100 * time.Millisecond) {
			if cond() {
				return
			}
		}
		t.Fatalf("Zeitlimit: %s", what)
	}
	waitFor("Zertifikat des VMware-Hosts", func() bool {
		return confirmVMware(s, created.ID, "AB:12") == 200
	})
	// the host polls under its own identity and reports its VMs, but no
	// restore target (that is the proxy's Hyper-V)
	waitFor("VMs des VMware-Hosts", func() bool {
		var n int
		s.db.QueryRow(`SELECT COUNT(*) FROM vms WHERE agent_id=?`, created.ID).Scan(&n)
		return n == 1
	})
	var osv, target string
	s.db.QueryRow(`SELECT os_version,COALESCE(vm_target,'') FROM agents WHERE id=?`, created.ID).Scan(&osv, &target)
	if !strings.Contains(osv, "VMware ESXi") || target != "" {
		t.Fatalf("Host meldet %q, Ziel %q", osv, target)
	}
	if seenConn.Host != "192.168.1.50" || seenConn.Password != "geheim1" || seenConn.Thumbprint != "ab12" {
		t.Fatalf("Verbindung: %+v", seenConn)
	}
	conf, _ := os.ReadFile(filepath.Join(home, "agent.json"))
	if !strings.Contains(string(conf), created.ID) {
		t.Fatalf("Proxy hat den Host nicht gespeichert: %s", conf)
	}

	wait := func(id int64) (string, string, string) {
		var status, msg, snap string
		waitFor("Auftrag", func() bool {
			s.db.QueryRow(`SELECT status,message,snapshot_id FROM jobs WHERE id=?`, id).Scan(&status, &msg, &snap)
			return status == "success" || status == "failed"
		})
		return status, msg, snap
	}
	id, _ := s.enqueue(created.ID, 0, proto.JobBackup, proto.BackupParams{Kind: proto.KindVM}, "test")
	if st, msg, snapID := wait(id); st != "success" {
		t.Fatalf("VM-Backup: %s %s", st, msg)
	} else {
		sn, err := s.loadSnapshot(snapID)
		if err != nil {
			t.Fatal(err)
		}
		if sn.AgentID != created.ID || sn.Hostname != "esxi01" || sn.OS != "vmware" || sn.Machine != nil || len(sn.Volumes) != 1 || sn.Volumes[0].Key != "web01" {
			t.Fatalf("Backup: %+v", sn)
		}
	}
	id, _ = s.enqueue(created.ID, 0, proto.JobBackup, proto.BackupParams{Kind: "image"}, "test")
	if st, msg, _ := wait(id); st != "failed" || !strings.Contains(msg, "nur VMs") {
		t.Fatalf("Image-Backup eines VMware-Hosts: %s %s", st, msg)
	}

	// removed: the proxy forgets it
	ur := httptest.NewRecorder()
	req := httptest.NewRequest("POST", "/api/agents/"+created.ID+"/uninstall", nil)
	req.SetPathValue("id", created.ID)
	s.handleAgentUninstall(ur, req, admin)
	waitFor("Proxy vergisst den Host", func() bool {
		conf, _ := os.ReadFile(filepath.Join(home, "agent.json"))
		return !strings.Contains(string(conf), created.ID)
	})
}
