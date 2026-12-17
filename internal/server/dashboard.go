package server

import (
	"context"
	"sort"
	"time"

	"github.com/robfig/cron/v3"

	"bastion/internal/proto"
)

// Keep the last reading per server day. Volume usage includes non-Bastion
// data and may shrink after cleanup, unlike cumulative snapshot uploads.
func (s *Server) sampleVolumes(ctx context.Context) {
	ticker := time.NewTicker(time.Hour)
	defer ticker.Stop()
	for {
		s.recordVolumes(time.Now())
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}

func (s *Server) recordVolumes(t time.Time) {
	if _, err := s.db.Exec("DELETE FROM volume_history WHERE day<? OR storage_id NOT IN (SELECT id FROM storages)", t.AddDate(0, 0, -29).Format(time.DateOnly)); err != nil {
		s.log.Printf("Speicherverlauf bereinigen: %v", err)
	}
	for _, id := range s.storageIDs() {
		row, _, err := s.storageRow(id)
		if err != nil {
			continue
		}
		if _, err = s.storeByID(id); err != nil {
			continue
		}
		free, total := diskFree(row.Path)
		if total <= 0 || free < 0 || free > total {
			continue
		}
		_, err = s.db.Exec(`INSERT INTO volume_history(storage_id,day,at,free,total) VALUES(?,?,?,?,?)
  ON CONFLICT(storage_id,day) DO UPDATE SET at=excluded.at,free=excluded.free,total=excluded.total`, id, t.Format(time.DateOnly), t.Unix(), free, total)
		if err != nil {
			s.log.Printf("Speicherverlauf %d: %v", id, err)
		}
	}
}

type volumeReading struct {
	At    int64 `json:"at"`
	Free  int64 `json:"free"`
	Total int64 `json:"total"`
}

func (s *Server) volumeHistory() (map[int64][]volumeReading, error) {
	out := map[int64][]volumeReading{}
	rows, err := s.db.Query("SELECT storage_id,at,free,total FROM volume_history ORDER BY at")
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var id int64
		var v volumeReading
		if err := rows.Scan(&id, &v.At, &v.Free, &v.Total); err != nil {
			return nil, err
		}
		out[id] = append(out[id], v)
	}
	return out, rows.Err()
}

type backupHealth struct {
	Agent  string `json:"agent_id"`
	VM     string `json:"vm_id,omitempty"`
	Host   string `json:"host,omitempty"`
	Name   string `json:"name"`
	Last   int64  `json:"last"`
	Broken bool   `json:"broken"`
}

// A VM snapshot protects the guests it actually contains, not the host OS.
func (s *Server) backupHealth() ([]backupHealth, error) {
	return s.backupHealthWithVMs(s.listVMs(""))
}

func (s *Server) backupHealthWithVMs(guests map[string][]vmRow) ([]backupHealth, error) {
	rows, err := s.db.Query(`SELECT a.id,a.hostname,COALESCE(b.time,0),
 COALESCE(b.damaged=1 OR (b.verified>0 AND b.verify_ok=0),0)
 FROM agents a LEFT JOIN snapshots b ON b.id=(SELECT id FROM snapshots
 WHERE agent_id=a.id AND deleted=0 AND kind<>? ORDER BY time DESC,rowid DESC LIMIT 1)
 WHERE a.removed=0 ORDER BY lower(a.hostname)`, proto.KindVM)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	hosts := []backupHealth{}
	for rows.Next() {
		var h backupHealth
		if err := rows.Scan(&h.Agent, &h.Name, &h.Last, &h.Broken); err != nil {
			return nil, err
		}
		hosts = append(hosts, h)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	out := []backupHealth{}
	for _, h := range hosts {
		out = append(out, h)
		for _, v := range guests[h.Agent] {
			if v.Gone == 0 {
				out = append(out, backupHealth{Agent: h.Agent, VM: v.ID, Host: h.Name, Name: v.Name, Last: v.LastBackup, Broken: v.broken})
			}
		}
	}
	return out, nil
}

type scheduledPlan struct {
	ID    int64  `json:"id"`
	Name  string `json:"name"`
	Count int    `json:"count"`
	First string `json:"first"`
	Last  string `json:"last"`
}

type calendarDay struct {
	Date  string          `json:"date"`
	Plans []scheduledPlan `json:"plans"`
}

func (s *Server) backupCalendar(t time.Time) ([]calendarDay, error) {
	days := make([]calendarDay, 7)
	for i := range days {
		days[i] = calendarDay{t.AddDate(0, 0, i).Format(time.DateOnly), []scheduledPlan{}}
	}
	rows, err := s.db.Query("SELECT id,name,schedule FROM plans WHERE enabled=1 AND schedule<>'' ORDER BY name")
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var id int64
		var name, expr string
		if err := rows.Scan(&id, &name, &expr); err != nil {
			return nil, err
		}
		schedule, err := cronParser.Parse(expr)
		if err != nil {
			continue
		}
		next := schedule.Next(t)
		for i := range days {
			start := t.AddDate(0, 0, i)
			end := time.Date(start.Year(), start.Month(), start.Day()+1, 0, 0, 0, 0, t.Location())
			p := scheduledPlan{ID: id, Name: name}
			for !next.IsZero() && next.Before(end) {
				if interval, ok := schedule.(cron.ConstantDelaySchedule); ok {
					p.First = next.Format("15:04")
					p.Count = int((end.Sub(next)-1)/interval.Delay) + 1
					p.Last = next.Add(time.Duration(p.Count-1) * interval.Delay).Format("15:04")
					next = next.Add(time.Duration(p.Count) * interval.Delay)
					break
				}
				p.Last = next.In(t.Location()).Format("15:04")
				if p.Count == 0 {
					p.First = p.Last
				}
				p.Count++
				next = schedule.Next(next)
			}
			if p.Count > 0 {
				days[i].Plans = append(days[i].Plans, p)
			}
		}
	}
	for _, day := range days {
		sort.SliceStable(day.Plans, func(i, j int) bool { return day.Plans[i].First < day.Plans[j].First })
	}
	return days, rows.Err()
}
