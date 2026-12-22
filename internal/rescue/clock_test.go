package rescue

import (
	"testing"
	"time"

	"bastion/internal/proto"
)

func TestServerTime(t *testing.T) {
	berlin, err := time.LoadLocation("Europe/Berlin")
	if err != nil {
		t.Skip(err)
	}
	old := time.Local
	defer func() {
		time.Local = old
		clock.known, clock.skew, clock.zones = false, 0, nil
	}()
	time.Local = time.FixedZone("PST", -8*3600)
	winter := time.Date(2026, 12, 22, 2, 22, 0, 0, berlin)
	summer := time.Date(2026, 7, 1, 14, 5, 0, 0, berlin)
	server := winter.Add(time.Hour)
	setClock(proto.ServerTime{Now: server.Unix(), Zones: proto.ZoneOffsets(server)})
	for _, want := range []time.Time{winter, summer} {
		if got := serverTime(time.Unix(want.Unix(), 0)).Format("02.01.2006 15:04"); got != want.Format("02.01.2006 15:04") {
			t.Errorf("%s statt %s", got, want.Format("02.01.2006 15:04"))
		}
	}
	if d := clockNow().Sub(server); d < -2*time.Second || d > 5*time.Second {
		t.Errorf("Uhr weicht um %s ab", d)
	}
}
