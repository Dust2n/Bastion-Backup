package transfer

import (
	"context"
	"errors"
	"testing"
	"time"

	"bastion/internal/client"
	"bastion/internal/repo"
)

func TestRetryStopsAtOnce(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	u := &Uploader{ctx: ctx, known: map[repo.ID]struct{}{}}
	if u.retry(&client.HTTPError{Status: 507, Msg: "voll"}, 0) {
		t.Error("507 wird wiederholt")
	}
	if u.retry(&client.HTTPError{Status: 400}, 0) {
		t.Error("400 wird wiederholt")
	}
	// a cancel during the wait ends it at once instead of after up to 10 s
	go func() { time.Sleep(50 * time.Millisecond); cancel() }()
	start := time.Now()
	if u.retry(errors.New("netz"), 4) || time.Since(start) > 2*time.Second {
		t.Errorf("Abbruch während der Wartezeit: %v", time.Since(start))
	}
	if _, err := u.Add([]byte("x")); err == nil {
		t.Error("Add nach Abbruch ohne Fehler")
	}
}
