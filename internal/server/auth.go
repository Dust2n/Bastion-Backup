package server

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"net/http"
	"os"
	"slices"
	"strings"
	"time"

	"golang.org/x/crypto/argon2"
)

func sha(s string) string {
	h := sha256.Sum256([]byte(s))
	return hex.EncodeToString(h[:])
}

func randToken(n int) string { return base64.RawURLEncoding.EncodeToString(random(n)) }

const codeAlphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"

func randCode(n int) string {
	b := random(n)
	for i := range b {
		b[i] = codeAlphabet[int(b[i])%len(codeAlphabet)]
	}
	return string(b)
}

func hashPassword(pw string) string {
	salt := random(16)
	h := argon2.IDKey([]byte(pw), salt, 2, 64*1024, 2, 32)
	return "argon2id$" + base64.RawStdEncoding.EncodeToString(salt) + "$" + base64.RawStdEncoding.EncodeToString(h)
}

func checkPassword(stored, pw string) bool {
	p := strings.Split(stored, "$")
	if len(p) != 3 || p[0] != "argon2id" {
		return false
	}
	salt, err1 := base64.RawStdEncoding.DecodeString(p[1])
	want, err2 := base64.RawStdEncoding.DecodeString(p[2])
	if err1 != nil || err2 != nil {
		return false
	}
	got := argon2.IDKey([]byte(pw), salt, 2, 64*1024, 2, 32)
	return subtle.ConstantTimeCompare(got, want) == 1
}

func (s *Server) ensureAdmin() error {
	var n int
	s.db.QueryRow(`SELECT COUNT(*) FROM users`).Scan(&n)
	if n > 0 {
		return s.firstSuper()
	}
	pw := randCode(12)
	if _, err := s.db.Exec(`INSERT INTO users(name,pw,role,created) VALUES('admin',?,?,?)`, hashPassword(pw), "super", now()); err != nil {
		return err
	}
	f := s.path("initial-admin-password.txt")
	os.WriteFile(f, []byte("Benutzer: admin\nPasswort: "+pw+"\n"), 0o600)
	s.log.Printf("Erster Administrator angelegt: admin, Passwort in %s (bitte nach der Anmeldung ändern)", f)
	return nil
}

type user struct {
	ID     int64
	Name   string
	Role   string
	Source string // "" = local account, "ad" = Active Directory
}

var roleNames = map[string]string{"viewer": "Auditor", "restore": "Restore-Operator", "operator": "Backup-Operator",
	"admin": "Administrator", "super": "Superadministrator"}

// rights lists who may do what. The backup operator restores files, but only
// the restore operator and administrators restore machines.
var rights = map[string][]string{
	"viewer":   {"viewer", "restore", "operator", "admin", "super"},
	"files":    {"restore", "operator", "admin", "super"},
	"operator": {"operator", "admin", "super"},
	"restore":  {"restore", "admin", "super"},
	"admin":    {"admin", "super"},
	"super":    {"super"},
}

func allowed(role, right string) bool { return slices.Contains(rights[right], role) }

// firstSuper: up to 0.6.0 every administrator could do everything. They keep
// that as super administrators when the role is introduced.
func (s *Server) firstSuper() error {
	_, err := s.db.Exec(`UPDATE users SET role='super' WHERE role='admin' AND NOT EXISTS(SELECT 1 FROM users WHERE role='super' AND source='')`)
	return err
}

// sessionUser returns the logged-in user from the session cookie (web UI)
// or from "Authorization: Bearer session:<token>" (rescue environment).
// header reports the latter, which is not sent automatically by browsers
// and therefore needs no CSRF check.
func (s *Server) sessionUser(r *http.Request) (u *user, header bool) {
	tok := ""
	if h := r.Header.Get("Authorization"); strings.HasPrefix(h, "Bearer session:") {
		tok, header = strings.TrimPrefix(h, "Bearer session:"), true
	} else if c, err := r.Cookie("bastion_session"); err == nil {
		tok = c.Value
	}
	if tok == "" {
		return nil, false
	}
	var x user
	var seen int64
	var web bool
	err := s.db.QueryRow(`SELECT u.id,u.name,u.role,u.source,s.seen,s.web FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.hash=? AND s.expires>?`,
		sha(tok), now()).Scan(&x.ID, &x.Name, &x.Role, &x.Source, &seen, &web)
	if err != nil {
		return nil, false
	}
	// The web UI polls all the time. Only requests it marks after a key or
	// mouse action, and changes, count as activity.
	if idle := int64(s.settingInt("session_idle_minutes", 30)) * 60; web && idle > 0 {
		if seen < now()-idle {
			s.db.Exec(`DELETE FROM sessions WHERE hash=?`, sha(tok))
			return nil, false
		}
		if (r.Method != "GET" || r.Header.Get("X-Bastion-Active") == "1") && seen < now()-15 {
			s.db.Exec(`UPDATE sessions SET seen=? WHERE hash=?`, now(), sha(tok))
		}
	}
	return &x, header
}

// admin wraps an admin API handler with authentication, role check and a
// CSRF check (mutating requests need the X-Bastion header, which browsers
// do not send cross-site without CORS).
func (s *Server) admin(right string, h func(http.ResponseWriter, *http.Request, *user)) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		u, header := s.sessionUser(r)
		if u == nil {
			httpErr(w, 401, "nicht angemeldet")
			return
		}
		if r.Method != "GET" && !header && r.Header.Get("X-Bastion") != "1" {
			httpErr(w, 403, "CSRF-Prüfung fehlgeschlagen")
			return
		}
		if !allowed(u.Role, right) {
			httpErr(w, 403, "keine Berechtigung (Rolle %s nötig)", roleNames[rights[right][0]])
			return
		}
		h(w, r, u)
	}
}

// Failed logins are limited per address: 10 wrong passwords within 5
// minutes. Successful logins do not count, so scripts and several
// administrators behind one address do not lock each other out. An account
// is never locked, or anyone could keep its owner out: from 30 failures on,
// each further login only takes longer.
const (
	userFailFactor = 3
	maxLoginDelay  = 5 * time.Second
)

func (s *Server) loginBlocked(r *http.Request, name string) bool {
	if s.login.blocked("ip:" + clientIP(r)) {
		return true
	}
	if d := s.loginDelay(name); d > 0 {
		select {
		case <-time.After(d):
		case <-r.Context().Done():
			return true
		}
	}
	return false
}

func (s *Server) loginDelay(name string) time.Duration {
	s.login.mu.Lock()
	n := len(s.login.recent("user:" + strings.ToLower(name)))
	s.login.mu.Unlock()
	over := n - s.login.max*userFailFactor + 1
	return min(maxLoginDelay, time.Duration(max(0, over))*250*time.Millisecond)
}

func (s *Server) loginFailed(r *http.Request, name string) {
	s.login.fail("ip:" + clientIP(r))
	s.login.fail("user:" + strings.ToLower(name))
}

// sessionHash is the stored form of the session token of a request.
func sessionHash(r *http.Request) string {
	if h := r.Header.Get("Authorization"); strings.HasPrefix(h, "Bearer session:") {
		return sha(strings.TrimPrefix(h, "Bearer session:"))
	}
	if c, err := r.Cookie("bastion_session"); err == nil {
		return sha(c.Value)
	}
	return ""
}

func (s *Server) handleLogin(w http.ResponseWriter, r *http.Request) {
	u := s.signIn(w, r, "login_failed")
	if u == nil {
		return
	}
	tok := randToken(32)
	s.db.Exec(`DELETE FROM sessions WHERE expires<?`, now())
	if _, err := s.db.Exec(`INSERT INTO sessions(hash,user_id,expires,seen,web) VALUES(?,?,?,?,1)`, sha(tok), u.ID, now()+12*3600, now()); err != nil {
		httpErr(w, 500, "%v", err)
		return
	}
	http.SetCookie(w, &http.Cookie{Name: "bastion_session", Value: tok, Path: "/", HttpOnly: true, Secure: true,
		SameSite: http.SameSiteStrictMode, MaxAge: 12 * 3600})
	s.audit(u.Name, "login", clientIP(r))
	writeJSON(w, map[string]string{"ok": "1"})
}

// handleRescueLogin lets someone who may restore machines choose a backup from inside the
// rescue environment. It returns a short-lived session token for the
// Authorization header instead of a cookie.
func (s *Server) handleRescueLogin(w http.ResponseWriter, r *http.Request) {
	u := s.signIn(w, r, "rescue_login_failed")
	if u == nil {
		return
	}
	if !allowed(u.Role, "restore") {
		httpErr(w, 403, "Für eine Image-Wiederherstellung ist die Rolle Administrator oder Restore-Operator nötig")
		return
	}
	tok := randToken(32)
	s.db.Exec(`INSERT INTO sessions(hash,user_id,expires) VALUES(?,?,?)`, sha(tok), u.ID, now()+2*3600)
	s.audit(u.Name, "rescue_login", clientIP(r))
	writeJSON(w, map[string]string{"token": tok})
}

func (s *Server) handleLogout(w http.ResponseWriter, r *http.Request) {
	if c, err := r.Cookie("bastion_session"); err == nil {
		s.db.Exec(`DELETE FROM sessions WHERE hash=?`, sha(c.Value))
	}
	http.SetCookie(w, &http.Cookie{Name: "bastion_session", Value: "", Path: "/", MaxAge: -1, Secure: true, HttpOnly: true})
	writeJSON(w, map[string]string{"ok": "1"})
}

// principal is an authenticated agent or rescue environment.
type principal struct {
	AgentID string
	// set for rescue environments (restore token)
	RestoreJob  int64
	RestoreSnap string
	ImageGuest  bool
}

// activeRestore: the job of restore token t is still wanted.
const activeRestore = `EXISTS (SELECT 1 FROM jobs WHERE id=t.job_id AND status IN ('queued','waiting','running') AND cancel=0)`

func (p *principal) restore() bool { return p.RestoreJob != 0 }

func (s *Server) agentAuth(r *http.Request) (*principal, error) {
	h := r.Header.Get("Authorization")
	if !strings.HasPrefix(h, "Bearer ") {
		return nil, errors.New("keine Anmeldung")
	}
	tok := strings.TrimPrefix(h, "Bearer ")
	switch {
	case strings.HasPrefix(tok, "agent:"):
		parts := strings.SplitN(tok, ":", 3)
		if len(parts) != 3 {
			return nil, errors.New("ungültiges Token")
		}
		var hash string
		if err := s.db.QueryRow(`SELECT secret_hash FROM agents WHERE id=?`, parts[1]).Scan(&hash); err != nil {
			return nil, errors.New("Agent unbekannt")
		}
		provided := sha(parts[2])
		if subtle.ConstantTimeCompare([]byte(hash), []byte(provided)) != 1 {
			if r.Method == http.MethodPost && r.URL.Path == "/api/agent/poll" && s.activateReplacement(parts[1], provided) {
				return &principal{AgentID: parts[1]}, nil
			}
			return nil, errors.New("Agent-Geheimnis falsch")
		}
		return &principal{AgentID: parts[1]}, nil
	case strings.HasPrefix(tok, "restore:"):
		p := &principal{}
		var active bool
		err := s.db.QueryRow(`SELECT t.job_id,t.snapshot_id,t.agent_id,g.job_id IS NOT NULL,`+activeRestore+`
			FROM restore_tokens t LEFT JOIN vm_guest g ON g.job_id=t.job_id
			WHERE t.hash=? AND t.expires>? AND (g.job_id IS NULL OR EXISTS
			(SELECT 1 FROM jobs WHERE id=g.job_id AND status='running' AND cancel=0))`,
			sha(strings.TrimPrefix(tok, "restore:")), now()).Scan(&p.RestoreJob, &p.RestoreSnap, &p.AgentID, &p.ImageGuest, &active)
		if err != nil {
			return nil, errors.New("Wiederherstellungs-Token ungültig oder abgelaufen")
		}
		// After a cancellation the token still reports progress and result
		// (the reply tells the rescue system to stop), but reads nothing.
		if !active && !strings.HasPrefix(r.URL.Path, "/api/agent/jobs/") {
			return nil, errors.New("Die Wiederherstellung wurde beendet oder abgebrochen")
		}
		return p, nil
	}
	return nil, errors.New("ungültiges Token")
}

func (s *Server) agentOnly(h func(http.ResponseWriter, *http.Request, *principal)) http.HandlerFunc {
	return s.agentOrRestore(func(w http.ResponseWriter, r *http.Request, p *principal) {
		if p.restore() {
			httpErr(w, 403, "nicht erlaubt")
			return
		}
		h(w, r, p)
	})
}

func (s *Server) agentOrRestore(h func(http.ResponseWriter, *http.Request, *principal)) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		p, err := s.agentAuth(r)
		if err != nil {
			httpErr(w, 401, "%v", err)
			return
		}
		h(w, r, p)
	}
}

// seal/open encrypt stored credentials with the vault key.
func (s *Server) seal(plain string) []byte {
	block, _ := aes.NewCipher(s.vault)
	g, _ := cipher.NewGCM(block)
	nonce := random(g.NonceSize())
	return g.Seal(nonce, nonce, []byte(plain), nil)
}

func (s *Server) unseal(b []byte) (string, error) {
	block, _ := aes.NewCipher(s.vault)
	g, _ := cipher.NewGCM(block)
	if len(b) < g.NonceSize() {
		return "", errors.New("Daten beschädigt")
	}
	p, err := g.Open(nil, b[:g.NonceSize()], b[g.NonceSize():], nil)
	return string(p), err
}
