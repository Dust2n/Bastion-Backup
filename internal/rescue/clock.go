package rescue

import (
	"context"
	"sync"
	"time"

	"bastion/internal/client"
	"bastion/internal/proto"
)

// The rescue system knows neither its time zone (WinPE assumes Pacific time)
// nor, in a new VM, the right time. Times are therefore shown as the server
// shows them.
var clock struct {
	mu    sync.Mutex
	known bool
	skew  time.Duration
	zones []proto.ZoneOffset
}

func syncClock(ctx context.Context, c *client.Client) {
	var st proto.ServerTime
	if _, err := c.JSON(ctx, "GET", "/api/rescue/time", nil, &st); err == nil && st.Now > 0 {
		setClock(st)
	}
}

func setClock(st proto.ServerTime) {
	clock.mu.Lock()
	defer clock.mu.Unlock()
	clock.known, clock.zones = true, st.Zones
	clock.skew = time.Until(time.Unix(st.Now, 0))
}

// setZones takes over the time zone of a machine from its export file, for
// the time of the backup. The clock stays as it is: nobody is there to ask.
func setZones(z []proto.ZoneOffset) {
	clock.mu.Lock()
	defer clock.mu.Unlock()
	clock.zones = z
}

// serverTime returns t in the time zone of the server.
func serverTime(t time.Time) time.Time {
	clock.mu.Lock()
	defer clock.mu.Unlock()
	for _, z := range clock.zones { // newest first
		if t.Unix() >= z.From {
			return t.In(time.FixedZone("", z.Offset))
		}
	}
	return t.Local()
}

// clockNow is the current time according to the server.
func clockNow() time.Time {
	clock.mu.Lock()
	known, skew := clock.known, clock.skew
	clock.mu.Unlock()
	if !known {
		return time.Now()
	}
	return serverTime(time.Now().Add(skew))
}
