package server

import (
	"context"
	"net/http"
	"sync"
	"time"
)

// Load of the backup server for the dashboard. Only the last hour is kept,
// and only in memory: after a restart the curves start again.
const (
	metricsEvery = 15 * time.Second
	metricsKept  = int(time.Hour / metricsEvery)
)

type metricsSample struct {
	At       int64   `json:"at"`
	CPU      float64 `json:"cpu_percent"`
	RAMUsed  int64   `json:"ram_used_bytes"`
	RAMTotal int64   `json:"ram_total_bytes"`
	TX       int64   `json:"tx_bytes_per_second"`
	RX       int64   `json:"rx_bytes_per_second"`
}

// loadReading holds the counters of the operating system at one moment.
// CPU and network count up since the start of the machine.
type loadReading struct {
	at                time.Time
	cpuBusy, cpuTotal uint64
	ramUsed, ramTotal int64
	tx, rx            uint64
}

type metricsLog struct {
	mu      sync.Mutex
	samples []metricsSample // ascending
}

func (m *metricsLog) add(v metricsSample) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.samples = append(m.samples, v)
	if n := len(m.samples) - metricsKept; n > 0 {
		m.samples = append([]metricsSample(nil), m.samples[n:]...)
	}
}

func (m *metricsLog) list() []metricsSample {
	m.mu.Lock()
	defer m.mu.Unlock()
	return append([]metricsSample{}, m.samples...)
}

// loadBetween turns two readings into the average load between them. A
// counter that went backwards (network card removed) counts as no traffic.
func loadBetween(a, b loadReading) (metricsSample, bool) {
	seconds := b.at.Sub(a.at).Seconds()
	if seconds <= 0 || b.cpuTotal <= a.cpuTotal || b.cpuBusy < a.cpuBusy {
		return metricsSample{}, false
	}
	rate := func(from, to uint64) int64 {
		if to < from {
			return 0
		}
		return int64(float64(to-from) / seconds)
	}
	cpu := 100 * float64(b.cpuBusy-a.cpuBusy) / float64(b.cpuTotal-a.cpuTotal)
	return metricsSample{
		At:       b.at.Unix(),
		CPU:      min(cpu, 100),
		RAMUsed:  b.ramUsed,
		RAMTotal: b.ramTotal,
		TX:       rate(a.tx, b.tx),
		RX:       rate(a.rx, b.rx),
	}, true
}

// sampleMetrics records the load until ctx ends. Where the operating system
// is not supported the list stays empty.
func (s *Server) sampleMetrics(ctx context.Context) {
	last, err := readLoad()
	if err != nil {
		s.log.Printf("Messwerte nicht verfügbar: %v", err)
		return
	}
	// the first value after a second, so that the dashboard is not empty
	timer := time.NewTimer(time.Second)
	defer timer.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-timer.C:
		}
		timer.Reset(metricsEvery)
		next, err := readLoad()
		if err != nil {
			continue
		}
		if v, ok := loadBetween(last, next); ok {
			s.metrics.add(v)
		}
		last = next
	}
}

func (s *Server) handleServerMetrics(w http.ResponseWriter, r *http.Request, u *user) {
	writeJSON(w, map[string]any{"samples": s.metrics.list()})
}
