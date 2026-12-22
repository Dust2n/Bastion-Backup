package server

import (
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"net/http"
	"strings"
	"time"

	"github.com/go-ldap/ldap/v3"
)

// Login with Active Directory accounts. The user signs in to the directory
// with the own password (nothing is stored here), a group per role decides
// what the account may do. Local accounts go first and keep working when no
// domain controller answers.

var (
	errBadLogin = errors.New("Benutzername oder Passwort falsch")
	errNoRole   = errors.New("Dieses Konto ist in keiner Gruppe, die Bastion verwenden darf")
)

// roleOrder from the most to the least powerful, for accounts in several
// groups.
var roleOrder = []string{"super", "admin", "operator", "restore", "viewer"}

type directoryUser struct {
	Name string // account@domain
	SID  string
	Role string // "" = in none of the groups
}

func (s *Server) directoryOn() bool {
	return s.setting("ad_server", "") != "" && s.setting("ad_domain", "") != ""
}

// directoryConn opens an encrypted connection to the first domain controller
// that answers. Its certificate must be trusted; ldap_insecure (computer
// search only) does not count here, because this decides who is let in.
func (s *Server) directoryConn() (*ldap.Conn, error) {
	pins := strings.Fields(strings.ReplaceAll(s.setting("ldap_fingerprints", ""), ",", " "))
	var errs []string
	for _, host := range strings.Fields(strings.ReplaceAll(s.setting("ad_server", ""), ",", " ")) {
		port, fixed := "636", false
		if h, p, err := net.SplitHostPort(host); err == nil { // own port: LDAPS there
			host, port, fixed = h, p, true
		}
		cfg, seen := ldapTLSConfig(host, pins, false)
		dial := ldap.DialWithDialer(&net.Dialer{Timeout: 5 * time.Second})
		l, err := ldap.DialURL("ldaps://"+net.JoinHostPort(host, port), dial, ldap.DialWithTLSConfig(cfg))
		if err != nil && !fixed && seen() == "" {
			if l, err = ldap.DialURL("ldap://"+net.JoinHostPort(host, "389"), dial); err == nil {
				l.SetTimeout(10 * time.Second)
				if err = l.StartTLS(cfg); err != nil {
					l.Close()
				}
			}
		}
		if err == nil {
			l.SetTimeout(15 * time.Second)
			return l, nil
		}
		if fp := seen(); fp != "" {
			err = fmt.Errorf("Zertifikat nicht vertrauenswürdig (%v), SHA-256-Fingerabdruck %s", err, fp)
		}
		errs = append(errs, host+": "+err.Error())
	}
	return nil, errors.New("Active Directory nicht erreichbar: " + strings.Join(errs, "; "))
}

// directoryLogin checks name and password and finds the role.
func (s *Server) directoryLogin(name, password string) (*directoryUser, error) {
	// a bind without a password succeeds as nobody
	if name == "" || password == "" {
		return nil, errBadLogin
	}
	l, err := s.directoryConn()
	if err != nil {
		return nil, err
	}
	defer l.Close()
	domain := s.setting("ad_domain", "")
	bind := name
	if !strings.ContainsAny(name, `\@`) {
		bind = name + "@" + domain
	}
	if err := l.Bind(bind, password); err != nil {
		if ldap.IsErrorWithCode(err, ldap.LDAPResultInvalidCredentials) {
			return nil, errBadLogin
		}
		return nil, fmt.Errorf("Anmeldung am Verzeichnis: %w", err)
	}
	// Who that is comes from the directory, not from what was typed: an
	// account of a trusted domain may have the same name as one of ours.
	who, err := l.WhoAmI(nil)
	if err != nil {
		return nil, fmt.Errorf("Konto nicht ermittelbar: %w", err)
	}
	principal := strings.TrimPrefix(who.AuthzID, "u:")
	_, sam, ok := strings.Cut(principal, `\`)
	if !ok || sam == "" {
		return nil, fmt.Errorf("Konto nicht ermittelbar (%q)", who.AuthzID)
	}
	base := s.setting("ad_base", "")
	if base == "" {
		root, err := l.Search(ldap.NewSearchRequest("", ldap.ScopeBaseObject, ldap.NeverDerefAliases, 0, 10, false,
			"(objectClass=*)", []string{"defaultNamingContext"}, nil))
		if err != nil || len(root.Entries) == 0 {
			return nil, errors.New("Basis-DN nicht ermittelbar, bitte angeben")
		}
		base = root.Entries[0].GetAttributeValue("defaultNamingContext")
	}
	find := func(filter string, attrs ...string) ([]*ldap.Entry, error) {
		res, err := l.Search(ldap.NewSearchRequest(base, ldap.ScopeWholeSubtree, ldap.NeverDerefAliases, 2, 15, false, filter, attrs, nil))
		if err != nil {
			return nil, err
		}
		return res.Entries, nil
	}
	found, err := find("(&(objectClass=user)(sAMAccountName="+ldap.EscapeFilter(sam)+"))", "objectSid", "msDS-PrincipalName")
	if err != nil {
		return nil, fmt.Errorf("Suche nach dem Konto: %w", err)
	}
	if len(found) != 1 || !strings.EqualFold(found[0].GetAttributeValue("msDS-PrincipalName"), principal) {
		return nil, errNoRole
	}
	u := &directoryUser{Name: strings.ToLower(sam + "@" + domain), SID: hex.EncodeToString(found[0].GetRawAttributeValue("objectSid"))}
	if u.SID == "" {
		return nil, errors.New("Konto ohne SID")
	}
	for _, role := range roleOrder {
		group := s.setting("ad_group_"+role, "")
		if group == "" {
			continue
		}
		// the long number: also members of groups inside the group
		g := ldap.EscapeFilter(group)
		in, err := find("(&(objectClass=group)(|(sAMAccountName="+g+")(distinguishedName="+g+"))(member:1.2.840.113556.1.4.1941:="+
			ldap.EscapeFilter(found[0].DN)+"))", "cn")
		if err != nil {
			return nil, fmt.Errorf("Suche nach der Gruppe %s: %w", group, err)
		}
		if len(in) > 0 {
			u.Role = role
			break
		}
	}
	return u, nil
}

// signInDirectory checks an account and keeps a row for it in users, so
// sessions, protocol and approvals work as for local accounts.
func (s *Server) signInDirectory(name, password string) (*user, error) {
	d, err := s.directoryLogin(name, password)
	if err != nil {
		return nil, err
	}
	if d.Role == "" {
		s.db.Exec(`DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE source='ad' AND sid=?)`, d.SID)
		s.db.Exec(`DELETE FROM users WHERE source='ad' AND sid=?`, d.SID)
		return nil, errNoRole
	}
	u := &user{Name: d.Name, Role: d.Role, Source: "ad"}
	if s.db.QueryRow(`SELECT id FROM users WHERE source='ad' AND sid=?`, d.SID).Scan(&u.ID) == nil {
		_, err = s.db.Exec(`UPDATE users SET name=?,role=? WHERE id=?`, d.Name, d.Role, u.ID)
		return u, err
	}
	res, err := s.db.Exec(`INSERT INTO users(name,pw,role,created,source,sid) VALUES(?,'',?,?,'ad',?)`, d.Name, d.Role, now(), d.SID)
	if err != nil {
		return nil, fmt.Errorf("Konto %s nicht angelegt: %w", d.Name, err)
	}
	u.ID, err = res.LastInsertId()
	return u, err
}

// authenticate checks a login: a local account if there is one with this
// name, otherwise the directory.
func (s *Server) authenticate(name, password string) (*user, error) {
	u := user{Name: name}
	var pw string
	err := s.db.QueryRow(`SELECT id,pw,role FROM users WHERE name=? AND source=''`, name).Scan(&u.ID, &pw, &u.Role)
	if err == nil {
		if !checkPassword(pw, password) {
			return nil, errBadLogin
		}
		return &u, nil
	}
	if !s.directoryOn() {
		return nil, errBadLogin
	}
	return s.signInDirectory(strings.TrimSpace(name), password)
}

// signIn is authenticate for a login form: it slows down guessing and
// answers the request itself when it returns nil.
func (s *Server) signIn(w http.ResponseWriter, r *http.Request, failed string) *user {
	var req struct{ Name, Password string }
	if err := readJSON(r, &req); err != nil {
		httpErr(w, 400, "ungültige Anfrage")
		return nil
	}
	if s.loginBlocked(r, req.Name) {
		httpErr(w, 429, "zu viele Anmeldeversuche, bitte später erneut versuchen")
		return nil
	}
	u, err := s.authenticate(req.Name, req.Password)
	switch {
	case err == nil:
		return u
	case errors.Is(err, errBadLogin):
		time.Sleep(500 * time.Millisecond)
		s.loginFailed(r, req.Name)
		s.audit(req.Name, failed, clientIP(r))
		httpErr(w, 401, "%v", err)
	case errors.Is(err, errNoRole):
		s.audit(req.Name, failed, clientIP(r)+": keine Gruppe")
		httpErr(w, 403, "%v", err)
	default: // details only in the log, nobody is signed in yet
		s.log.Printf("Anmeldung von %s: %v", req.Name, err)
		httpErr(w, 503, "Active Directory ist gerade nicht erreichbar oder falsch eingerichtet. Lokale Konten funktionieren weiter.")
	}
	return nil
}

// handleDirectoryTest tries an account with the saved settings.
func (s *Server) handleDirectoryTest(w http.ResponseWriter, r *http.Request, u *user) {
	var req struct{ Name, Password string }
	if err := readJSON(r, &req); err != nil {
		httpErr(w, 400, "ungültige Anfrage")
		return
	}
	if !s.directoryOn() {
		httpErr(w, 400, "Zuerst Domäne und Domänencontroller speichern")
		return
	}
	d, err := s.directoryLogin(strings.TrimSpace(req.Name), req.Password)
	if err != nil {
		httpErr(w, 400, "%v", err)
		return
	}
	if d.Role == "" {
		httpErr(w, 400, "%s: Anmeldung gelungen, aber in keiner der eingetragenen Gruppen", d.Name)
		return
	}
	writeJSON(w, map[string]string{"name": d.Name, "role": d.Role})
}
