package agent

import (
	"encoding/json"
	"os"
	"path/filepath"
	"time"

	"bastion/internal/proto"
)

// restoredMarkerPath is the note the rescue system leaves next to the agent
// configuration of a restored system.
func restoredMarkerPath() string {
	return filepath.Join(filepath.Dir(ConfigPath()), "restored.json")
}

// restoredMarkerFor: how long the agent sends the note. The host starts a
// restored VM before it reports the job as done, so the first polls can come
// before the server knows the restore succeeded.
const restoredMarkerFor = 30 * time.Minute

func readRestoredMarker() *proto.RestoredMarker {
	b, err := os.ReadFile(restoredMarkerPath())
	if err != nil {
		return nil
	}
	var m proto.RestoredMarker
	if json.Unmarshal(b, &m) != nil || m.JobID == 0 {
		os.Remove(restoredMarkerPath())
		return nil
	}
	return &m
}

// adoptIdentity switches to the identity the server created for this
// machine: it runs with the agent configuration of another machine (a
// restored image or a copied VM) while that machine is still in use.
func (a *Agent) adoptIdentity(job proto.Job) {
	var p proto.IdentityParams
	if json.Unmarshal(job.Params, &p) != nil || p.AgentID == "" || p.Secret == "" {
		a.log.Printf("Neue Identität vom Server unvollständig")
		return
	}
	cfg := *a.cfg
	cfg.AgentID, cfg.Secret = p.AgentID, p.Secret
	// saved first: after a restart the agent must not come back as the
	// other machine (the server would create yet another identity)
	if err := SaveConfig(&cfg); err != nil {
		a.log.Printf("Neue Identität %s nicht gespeichert: %v", p.AgentID, err)
		return
	}
	a.log.Printf("%s – dieser Rechner ist jetzt der eigene Agent %s (bisher %s)", p.Reason, p.AgentID, p.CloneOf)
	*a.cfg = cfg
	a.c = cfg.Client()
	a.layAt = time.Time{} // send layout and hardware for the new identity
	a.vmAt = time.Time{}
}
