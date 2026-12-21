package server

import (
	"encoding/json"
	"net/http/httptest"
	"testing"
	"time"
)

func TestLoadBetween(t *testing.T) {
	start := time.Unix(1000, 0)
	a := loadReading{at: start, cpuBusy: 10, cpuTotal: 100, tx: 1000, rx: 5000}
	b := loadReading{at: start.Add(10 * time.Second), cpuBusy: 35, cpuTotal: 200, ramUsed: 3, ramTotal: 8, tx: 2000, rx: 4000}
	v, ok := loadBetween(a, b)
	want := metricsSample{At: 1010, CPU: 25, RAMUsed: 3, RAMTotal: 8, TX: 100, RX: 0}
	if !ok || v != want {
		t.Fatalf("%+v statt %+v (%v)", v, want, ok)
	}
	if _, ok := loadBetween(b, a); ok {
		t.Fatal("rückwärts laufende Zähler angenommen")
	}
}

func TestMetricsKeepOneHour(t *testing.T) {
	s := testServer(t)
	w := httptest.NewRecorder()
	s.handleServerMetrics(w, nil, nil)
	if got := w.Body.String(); got != "{\"samples\":[]}\n" {
		t.Fatalf("ohne Messwerte: %q", got)
	}
	for i := range metricsKept + 5 {
		s.metrics.add(metricsSample{At: int64(i)})
	}
	w = httptest.NewRecorder()
	s.handleServerMetrics(w, nil, nil)
	var out struct{ Samples []metricsSample }
	if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil {
		t.Fatal(err)
	}
	if n := len(out.Samples); n != metricsKept || out.Samples[0].At != 5 || out.Samples[n-1].At != int64(metricsKept+4) {
		t.Fatalf("%d Messwerte, erster %d", n, out.Samples[0].At)
	}
}

func TestDashboardTotals(t *testing.T) {
	s := testServer(t)
	get := func() (d struct {
		SystemsTotal int    `json:"systems_total"`
		LastFinished *int64 `json:"last_backup_finished"`
		ServerName   string `json:"server_name"`
	}) {
		t.Helper()
		w := httptest.NewRecorder()
		s.handleDashboard(w, nil, nil)
		if err := json.Unmarshal(w.Body.Bytes(), &d); err != nil {
			t.Fatal(err)
		}
		return d
	}
	if d := get(); d.SystemsTotal != 0 || d.LastFinished != nil || d.ServerName == "" {
		t.Fatalf("leerer Server: %+v", d)
	}
	exec := func(q string) {
		t.Helper()
		if _, err := s.db.Exec(q); err != nil {
			t.Fatal(err)
		}
	}
	exec(`INSERT INTO agents(id,hostname,removed,imported) VALUES('a','host',0,0),('b','server',0,0),('c','weg',5,0),('d','import',0,1)`)
	// deleted guests and guests of a removed host do not count
	exec(`INSERT INTO vms(agent_id,id,name,gone) VALUES('a','1','vm1',0),('a','2','vm2',9),('c','3','vm3',0)`)
	exec(`INSERT INTO jobs(agent_id,type,status,finished) VALUES('a','backup','success',100),('b','backup','success',300),('b','backup','failed',900),('b','verify','success',950)`)
	if d := get(); d.SystemsTotal != 3 || d.LastFinished == nil || *d.LastFinished != 300 {
		t.Fatalf("Summen: %+v", d)
	}
}

func TestStorageVolumeID(t *testing.T) {
	dir := t.TempDir()
	if a, b := volumeID(dir), volumeID(t.TempDir()); a == "" || a != b {
		t.Fatalf("gleiches Laufwerk: %q und %q", a, b)
	}
	if v := volumeID(dir + "/fehlt"); v != "" {
		t.Fatalf("fehlender Pfad: %q", v)
	}
}
