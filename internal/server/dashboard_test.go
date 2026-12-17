package server

import (
	"encoding/json"
	"net/http/httptest"
	"testing"
	"time"
)

func TestDashboardCalendar(t *testing.T) {
	s := testServer(t)
	if _, err := s.db.Exec(`INSERT INTO plans(name,schedule,enabled) VALUES
 ('off','0 23 * * *',0),('manual','',1),('abend','0 22 * * *',1),('hour','0 * * * *',1),('interval','@every 1m',1)`); err != nil {
		t.Fatal(err)
	}
	days, err := s.backupCalendar(time.Date(2026, 12, 31, 21, 30, 0, 0, time.UTC))
	if err != nil {
		t.Fatal(err)
	}
	if len(days) != 7 || days[1].Date != "2027-01-01" || len(days[0].Plans) != 3 || days[0].Plans[0].Count != 149 || days[0].Plans[2].Count != 2 || days[1].Plans[0].Count != 24 {
		t.Fatalf("%+v", days)
	}
}

func TestDashboardHealth(t *testing.T) {
	s := testServer(t)
	if _, err := s.db.Exec(`INSERT INTO agents(id,hostname,removed) VALUES('a','host',0),('b','gone',1);
 INSERT INTO vms(agent_id,id,name,state,data,seen,gone) VALUES('a','vm1','Guest','Running','{}',1,0),('a','vm2','Old','Off','{}',1,1);
 INSERT INTO snapshots(id,agent_id,plan_id,time,kind,data,damaged,deleted) VALUES
 ('vm-backup','a',0,200,'vm','{"volumes":[{"fs":"hyperv","root":"vm1"}]}',1,0),
 ('old','a',0,100,'image','{}',0,1)`); err != nil {
		t.Fatal(err)
	}
	health, err := s.backupHealth()
	if err != nil || len(health) != 2 || health[0].Last != 0 || health[1].Last != 200 || !health[1].Broken {
		t.Fatalf("%v %+v", err, health)
	}
	w := httptest.NewRecorder()
	s.handleAgents(w, httptest.NewRequest("GET", "/api/agents?health=1", nil), nil)
	var inventory struct {
		Agents    []agentRow
		Health    []backupHealth
		At        int64
		StaleDays int `json:"stale_days"`
	}
	if err := json.Unmarshal(w.Body.Bytes(), &inventory); err != nil || len(inventory.Agents) != 2 ||
		len(inventory.Health) != 2 || inventory.Health[0] != health[0] || inventory.Health[1] != health[1] ||
		inventory.At == 0 || inventory.StaleDays != 3 {
		t.Fatal(err, w.Body.String())
	}
	s.db.Exec("UPDATE snapshots SET deleted=0,verified=300,verify_ok=0 WHERE id='old'")
	health, err = s.backupHealth()
	if err != nil || !health[0].Broken || health[0].Last != 100 {
		t.Fatal(err, health)
	}
}

func TestVolumeHistory(t *testing.T) {
	s := testServer(t)
	today := time.Now()
	for _, delta := range []int{-30, -29, 0, 0} {
		s.recordVolumes(today.AddDate(0, 0, delta))
	}
	history, err := s.volumeHistory()
	if err != nil || len(history[s.defaultStorage()]) != 2 {
		t.Fatal(err, history)
	}
	for path, n := range map[string]int{"/api/stats": 14, "/api/stats?days=30": 30} {
		w := httptest.NewRecorder()
		s.handleStats(w, httptest.NewRequest("GET", path, nil), nil)
		var out struct {
			Days     []any
			Calendar []calendarDay
		}
		if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil || len(out.Days) != n || (n == 30 && len(out.Calendar) != 7) {
			t.Fatal(err, w.Body.String())
		}
	}
}
