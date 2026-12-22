package server

import (
	"crypto/tls"
	"net"
	"net/http/httptest"
	"strings"
	"testing"

	"bastion/internal/client"

	ber "github.com/go-asn1-ber/asn1-ber"
	"github.com/go-ldap/ldap/v3"
)

func TestRoles(t *testing.T) {
	s := testServer(t)
	s.db.Exec(`INSERT INTO jobs(id,type,status) VALUES(1,'backup','queued'),(2,'restore_files','queued')`)
	as := map[string]func(string, string, string) *httptest.ResponseRecorder{}
	for _, r := range roleOrder {
		as[r] = signedIn(t, s, "konto-"+r, r, 100)
	}
	for _, c := range []struct{ method, path, may string }{
		{"GET", "agents", "super admin operator restore viewer"},
		{"POST", "snapshots/x/verify", "super admin operator restore"},
		{"POST", "snapshots/x/restore", "super admin operator restore"},
		{"POST", "snapshots/x/restore-image", "super admin restore"},
		{"POST", "snapshots/x/restore-vm", "super admin restore"},
		{"POST", "snapshots/x/keep", "super admin operator"},
		{"POST", "agents/x/backup", "super admin operator"},
		{"POST", "plans", "super admin"},
		{"GET", "deletion-requests", "super admin"},
		{"GET", "settings", "super admin"},
		{"POST", "settings/test-directory", "super"},
	} {
		for _, r := range roleOrder {
			may := strings.Contains(" "+c.may+" ", " "+r+" ")
			if w := as[r](c.method, c.path, "{}"); (w.Code != 403) != may {
				t.Errorf("%s: %s %s: %d %s", r, c.method, c.path, w.Code, w.Body)
			}
		}
	}
	want(t, as["restore"]("POST", "jobs/1/cancel", ""), 403, "")
	want(t, as["restore"]("POST", "jobs/2/cancel", ""), 200, "")
	want(t, as["operator"]("POST", "jobs/1/cancel", ""), 200, "")

	pw := `"password":"lang-genug-1"`
	want(t, as["admin"]("POST", "users", `{"name":"x1","role":"admin",`+pw+`}`), 403, "")
	want(t, as["admin"]("POST", "users", `{"name":"x1","role":"restore",`+pw+`}`), 200, "")
	want(t, as["super"]("POST", "users", `{"name":"x2","role":"admin",`+pw+`}`), 200, "")
	want(t, as["super"]("POST", "users", `{"name":"x@lab","role":"admin",`+pw+`}`), 400, "")
	id := func(name string) (v string) {
		s.db.QueryRow(`SELECT id FROM users WHERE name=?`, name).Scan(&v)
		return
	}
	want(t, as["admin"]("DELETE", "users/"+id("x2"), ""), 403, "")
	want(t, as["super"]("DELETE", "users/"+id("x2"), ""), 200, "")
	want(t, as["super"]("DELETE", "users/"+id("admin"), ""), 200, "") // the first account, another super remains
	// a directory account with the top role does not replace the local one
	s.db.Exec(`INSERT INTO users(name,pw,role,created,source,sid) VALUES('ad@lab','','super',1,'ad','01')`)
	s.db.Exec(`INSERT INTO sessions(hash,user_id,expires,seen,web) SELECT ?,id,?,?,1 FROM users WHERE name='ad@lab'`, sha("ad"), now()+99, now())
	w := do(s, "DELETE", "/api/users/"+id("konto-super"), "", map[string]string{"Cookie": "bastion_session=ad", "X-Bastion": "1"})
	want(t, w, 409, "letzte lokale")
}

func TestFirstSuper(t *testing.T) {
	s := testServer(t)
	role := func(name string) (r string) {
		s.db.QueryRow(`SELECT role FROM users WHERE name=?`, name).Scan(&r)
		return
	}
	if role("admin") != "super" {
		t.Fatal("erstes Konto:", role("admin"))
	}
	// a database of 0.6.0
	s.db.Exec(`UPDATE users SET role='admin'`)
	s.db.Exec(`INSERT INTO users(name,pw,role) VALUES('zwei','','admin'),('op','','operator')`)
	s.ensureAdmin()
	if role("admin") != "super" || role("zwei") != "super" || role("op") != "operator" {
		t.Fatal(role("admin"), role("zwei"), role("op"))
	}
	s.db.Exec(`INSERT INTO users(name,pw,role) VALUES('neu','','admin')`)
	s.ensureAdmin()
	if role("neu") != "admin" {
		t.Fatal("neuer Administrator beim nächsten Start hochgestuft")
	}
}

func TestIdleSession(t *testing.T) {
	s := testServer(t)
	signedIn(t, s, "anna", "viewer", 100)
	get := func(active string) int {
		return do(s, "GET", "/api/me", "", map[string]string{"Cookie": "bastion_session=anna", "X-Bastion-Active": active}).Code
	}
	at := func(ago int64) { s.db.Exec(`UPDATE sessions SET seen=? WHERE hash=?`, now()-ago, sha("anna")) }
	seen := func() (v int64) {
		s.db.QueryRow(`SELECT ? - seen FROM sessions WHERE hash=?`, now(), sha("anna")).Scan(&v)
		return
	}
	at(20 * 60)
	if get("") != 200 || seen() < 19*60 {
		t.Fatal("die automatische Abfrage verlängert die Sitzung")
	}
	if get("1") != 200 || seen() > 5 {
		t.Fatal("Eingabe verlängert die Sitzung nicht")
	}
	s.setSetting("session_idle_minutes", "0")
	at(5 * 3600)
	if get("") != 200 {
		t.Fatal("ausgeschaltet, trotzdem abgemeldet")
	}
	s.setSetting("session_idle_minutes", "")
	at(31 * 60)
	if get("1") != 401 || get("1") != 401 {
		t.Fatal("nach 31 Minuten noch angemeldet")
	}
	// rescue systems and scripts have no keyboard to watch
	addUser(s, "chef", "richtig-richtig")
	tok, _ := rescueLogin(t, s, "chef", "richtig-richtig")
	s.db.Exec(`UPDATE sessions SET seen=1 WHERE hash=?`, sha(tok))
	if w := do(s, "GET", "/api/me", "", map[string]string{"Authorization": "Bearer session:" + tok}); w.Code != 200 {
		t.Fatal(w.Code, w.Body)
	}
}

// fakeDC answers like a domain controller of firma.example with the accounts
// jdoe (nested in Backup-Admins), nobody and one of a trusted domain.
func fakeDC(t *testing.T, cert tls.Certificate) string {
	ln, err := tls.Listen("tcp", "127.0.0.1:0", &tls.Config{Certificates: []tls.Certificate{cert}})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { ln.Close() })
	str := func(v string) *ber.Packet {
		return ber.NewString(ber.ClassUniversal, ber.TypePrimitive, ber.TagOctetString, v, "")
	}
	serve := func(c net.Conn) {
		defer c.Close()
		who := ""
		for {
			p, err := ber.ReadPacket(c)
			if err != nil || len(p.Children) < 2 {
				return
			}
			op := p.Children[1]
			send := func(tag ber.Tag, code int, more ...*ber.Packet) {
				r := ber.Encode(ber.ClassApplication, ber.TypeConstructed, tag, nil, "")
				if tag != ldap.ApplicationSearchResultEntry {
					r.AppendChild(ber.NewInteger(ber.ClassUniversal, ber.TypePrimitive, ber.TagEnumerated, code, ""))
					r.AppendChild(str(""))
					r.AppendChild(str(""))
				}
				for _, m := range more {
					r.AppendChild(m)
				}
				msg := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSequence, nil, "")
				msg.AppendChild(ber.NewInteger(ber.ClassUniversal, ber.TypePrimitive, ber.TagInteger, p.Children[0].Value, ""))
				msg.AppendChild(r)
				c.Write(msg.Bytes())
			}
			entry := func(dn string, attrs ...string) {
				list := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSequence, nil, "")
				for i := 0; i < len(attrs); i += 2 {
					a := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSequence, nil, "")
					a.AppendChild(str(attrs[i]))
					set := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSet, nil, "")
					set.AppendChild(str(attrs[i+1]))
					a.AppendChild(set)
					list.AppendChild(a)
				}
				send(ldap.ApplicationSearchResultEntry, 0, str(dn), list)
			}
			switch op.Tag {
			case ldap.ApplicationBindRequest:
				name := op.Children[1].Value.(string)
				pw := op.Children[2].Data.String()
				who = map[string]string{"jdoe@firma.example": `FIRMA\jdoe`, `FIRMA\jdoe`: `FIRMA\jdoe`, "nobody@firma.example": `FIRMA\nobody`, `OTHER\jdoe`: `OTHER\jdoe`}[name]
				if who == "" || pw != "geheim" {
					send(ldap.ApplicationBindResponse, ldap.LDAPResultInvalidCredentials)
					continue
				}
				send(ldap.ApplicationBindResponse, 0)
			case ldap.ApplicationExtendedRequest:
				v := ber.NewString(ber.ClassContext, ber.TypePrimitive, 11, "u:"+who, "")
				send(ldap.ApplicationExtendedResponse, 0, v)
			case ldap.ApplicationSearchRequest:
				f, _ := ldap.DecompileFilter(op.Children[6])
				switch {
				case strings.Contains(f, "(objectClass=*)"):
					entry("", "defaultNamingContext", "DC=firma,DC=example")
				case strings.Contains(f, "(objectClass=user)") && strings.Contains(f, "=jdoe)"):
					entry("CN=J (Doe),DC=firma,DC=example", "objectSid", "\x01\x05jdoe", "msDS-PrincipalName", `FIRMA\jdoe`)
				case strings.Contains(f, "(objectClass=user)"):
					entry("CN=Nobody,DC=firma,DC=example", "objectSid", "\x01\x05nobody", "msDS-PrincipalName", `FIRMA\nobody`)
				case strings.Contains(f, "=Backup-Admins)") && strings.Contains(f, `CN=J \28Doe\29,DC=firma`):
					entry("CN=Backup-Admins,DC=firma,DC=example", "cn", "Backup-Admins")
				}
				send(ldap.ApplicationSearchResultDone, 0)
			default:
				return
			}
		}
	}
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			go serve(c)
		}
	}()
	return ln.Addr().String()
}

func TestDirectoryLogin(t *testing.T) {
	s := testServer(t)
	s.login = newRateLimiter(1000, 1)
	web := httptest.NewUnstartedServer(nil)
	web.StartTLS()
	cert := web.TLS.Certificates[0]
	web.Close()
	addr := fakeDC(t, cert)
	try := func(name, pw string) *httptest.ResponseRecorder {
		return do(s, "POST", "/api/login", `{"name":`+jsonStr(name)+`,"password":`+jsonStr(pw)+`}`, nil)
	}
	want(t, try("jdoe", "geheim"), 401, "") // not set up
	s.setSetting("ad_server", addr)
	s.setSetting("ad_domain", "firma.example")
	s.setSetting("ad_group_viewer", "Alle")
	s.setSetting("ad_group_admin", "Backup-Admins")
	s.setSetting("ldap_insecure", "1")
	// the certificate must be trusted, whatever the computer search accepts
	want(t, try("jdoe", "geheim"), 503, "Lokale Konten")
	anna := signedIn(t, s, "anna", "super", 100)
	fp := client.Fingerprint(cert.Certificate[0])
	want(t, anna("POST", "settings/test-directory", `{"name":"jdoe","password":"geheim"}`), 400, fp)
	s.setSetting("ldap_fingerprints", fp)
	want(t, anna("POST", "settings/test-directory", `{"name":"jdoe","password":"geheim"}`), 200, `"role":"admin"`)

	want(t, try("jdoe", "falsch"), 401, "")
	want(t, try("jdoe", ""), 401, "") // an anonymous bind would succeed
	want(t, try("nobody", "geheim"), 403, "Gruppe")
	want(t, try(`OTHER\jdoe`, "geheim"), 403, "Gruppe") // same name, other domain
	want(t, try("jdoe", "geheim"), 200, "")
	want(t, try(`FIRMA\jdoe`, "geheim"), 200, "")
	var n int
	var pw, role string
	s.db.QueryRow(`SELECT COUNT(*),MAX(pw),MAX(role) FROM users WHERE name='jdoe@firma.example' AND source='ad'`).Scan(&n, &pw, &role)
	if n != 1 || pw != "" || role != "admin" {
		t.Fatalf("Konto: %d %q %s", n, pw, role)
	}
	// the stored row is no local login
	want(t, try("jdoe@firma.example", ""), 401, "")
	// out of the group: the account and its sessions end
	s.setSetting("ad_group_admin", "Andere")
	want(t, try("jdoe", "geheim"), 403, "")
	s.db.QueryRow(`SELECT (SELECT COUNT(*) FROM users WHERE source='ad')+(SELECT COUNT(*) FROM sessions WHERE hash<>?)`, sha("anna")).Scan(&n)
	if n != 0 {
		t.Fatalf("%d Reste des Kontos", n)
	}
	// local accounts work without the directory
	s.setSetting("ad_server", "127.0.0.1:1")
	addUser(s, "chef", "richtig-richtig")
	want(t, try("chef", "richtig-richtig"), 200, "")
}
