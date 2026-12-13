package server

import (
	"bytes"
	"crypto"
	"crypto/tls"
	"crypto/x509"
	"encoding/base64"
	"encoding/pem"
	"errors"
	"net"
	"net/http"
	"net/url"
	"regexp"
	"strings"
	"time"

	"bastion/internal/client"
	"software.sslmate.com/src/go-pkcs12"
)

// Only the dedicated browser hostname selects this certificate. Agents and
// recovery media pin the original certificate, including on connections without SNI.
type webCertificate struct {
	host string
	pair tls.Certificate
}

func (s *Server) getCertificate(hello *tls.ClientHelloInfo) (*tls.Certificate, error) {
	c := s.webCert.Load()
	if c != nil && strings.EqualFold(hello.ServerName, c.host) {
		return &c.pair, nil
	}
	return &s.tlsCert, nil
}

func (c *webCertificate) info() map[string]any {
	if c == nil {
		return map[string]any{}
	}
	leaf := c.pair.Leaf
	return map[string]any{"host": c.host, "issuer": leaf.Issuer.String(), "names": leaf.DNSNames, "expires": leaf.NotAfter.Unix(), "fingerprint": client.Fingerprint(leaf.Raw), "intermediates": len(c.pair.Certificate) - 1}
}

var dnsLabel = regexp.MustCompile("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$")

func sameHost(host, address string) bool {
	u, err := url.Parse(address)
	return err == nil && strings.EqualFold(host, strings.TrimSuffix(u.Hostname(), "."))
}

func parseWebPFX(host string, data []byte, password string) (*webCertificate, []byte, error) {
	host = strings.ToLower(strings.TrimSpace(host))
	badHost := errors.New("Vollständigen DNS-Namen ohne Protokoll und Port eingeben")
	if len(host) > 253 || !strings.Contains(host, ".") || net.ParseIP(host) != nil {
		return nil, nil, badHost
	}
	for _, label := range strings.Split(host, ".") {
		if !dnsLabel.MatchString(label) {
			return nil, nil, badHost
		}
	}
	key, first, others, err := pkcs12.DecodeChain(data, password)
	if err != nil {
		return nil, nil, errors.New("PFX konnte nicht geöffnet werden. Passwort, Dateiformat und enthaltenen privaten Schlüssel prüfen.")
	}
	signer, ok := key.(crypto.Signer)
	if !ok {
		return nil, nil, errors.New("Nicht unterstützter privater Schlüssel")
	}
	pub, err := x509.MarshalPKIXPublicKey(signer.Public())
	if err != nil {
		return nil, nil, err
	}
	all := append([]*x509.Certificate{first}, others...)
	var leaf *x509.Certificate
	for _, c := range all {
		if !c.IsCA && bytes.Equal(c.RawSubjectPublicKeyInfo, pub) {
			leaf = c
			break
		}
	}
	if leaf == nil {
		return nil, nil, errors.New("Kein passendes Serverzertifikat zum privaten Schlüssel gefunden")
	}
	if err := leaf.VerifyHostname(host); err != nil {
		return nil, nil, errors.New("Der DNS-Name ist im Zertifikat nicht als alternativer Name (SAN) enthalten")
	}
	now := time.Now()
	if now.Before(leaf.NotBefore) || now.After(leaf.NotAfter) {
		return nil, nil, errors.New("Das Serverzertifikat ist abgelaufen oder noch nicht gültig")
	}
	if leaf.KeyUsage != 0 && leaf.KeyUsage&x509.KeyUsageDigitalSignature == 0 {
		return nil, nil, errors.New("Das Zertifikat erlaubt keine digitale Signatur")
	}
	serverAuth := len(leaf.ExtKeyUsage)+len(leaf.UnknownExtKeyUsage) == 0
	for _, use := range leaf.ExtKeyUsage {
		if use == x509.ExtKeyUsageAny || use == x509.ExtKeyUsageServerAuth {
			serverAuth = true
		}
	}
	if !serverAuth {
		return nil, nil, errors.New("Das Zertifikat ist nicht für Serverauthentifizierung ausgestellt")
	}
	// Windows exports may contain the root and unrelated certificates.
	// Send only the ordered intermediate chain, never add roots to client trust.
	var bundle bytes.Buffer
	seen := map[string]bool{}
	for c := leaf; c != nil; {
		if seen[string(c.Raw)] {
			return nil, nil, errors.New("Zyklische Zertifikatskette")
		}
		seen[string(c.Raw)] = true
		if c != leaf && c.CheckSignatureFrom(c) == nil {
			break
		}
		if now.Before(c.NotBefore) || now.After(c.NotAfter) {
			return nil, nil, errors.New("Zwischenzertifikat außerhalb des Gültigkeitszeitraums")
		}
		pem.Encode(&bundle, &pem.Block{Type: "CERTIFICATE", Bytes: c.Raw})
		var parent *x509.Certificate
		for _, p := range all {
			if p.IsCA && bytes.Equal(c.RawIssuer, p.RawSubject) && c.CheckSignatureFrom(p) == nil {
				parent = p
				break
			}
		}
		c = parent
	}
	der, err := x509.MarshalPKCS8PrivateKey(key)
	if err != nil {
		return nil, nil, err
	}
	pem.Encode(&bundle, &pem.Block{Type: "PRIVATE KEY", Bytes: der})
	c, err := webPair(host, bundle.Bytes())
	return c, bundle.Bytes(), err
}

func webPair(host string, b []byte) (*webCertificate, error) {
	pair, err := tls.X509KeyPair(b, b)
	if err != nil {
		return nil, err
	}
	pair.Leaf, err = x509.ParseCertificate(pair.Certificate[0])
	if err != nil {
		return nil, err
	}
	return &webCertificate{host, pair}, nil
}

const webCertKey = "web_cert_sealed"

func (s *Server) loadWebCertificate() error {
	raw := s.setting(webCertKey, "")
	if raw == "" {
		return nil
	}
	b, err := base64.StdEncoding.DecodeString(raw)
	if err != nil {
		return err
	}
	plain, err := s.unseal(b)
	if err != nil {
		return err
	}
	host, bundle, ok := strings.Cut(plain, "\n")
	if !ok || sameHost(host, s.PublicURL()) {
		return errors.New("ungültiger Webservername")
	}
	c, err := webPair(host, []byte(bundle))
	if err == nil {
		s.webCert.Store(c)
	}
	return err
}

func (s *Server) handleWebCertificate(w http.ResponseWriter, r *http.Request, u *user) {
	if r.Method == "GET" {
		writeJSON(w, s.webCert.Load().info())
		return
	}
	var c *webCertificate
	var value string
	var preview bool
	detail := "entfernt"
	if r.Method == "POST" {
		if r.TLS == nil {
			httpErr(w, 400, "Import nur über den HTTPS-Port von Bastion möglich")
			return
		}
		var req struct {
			Host, Password string
			PFX            []byte
			Preview        bool
		}
		r.Body = http.MaxBytesReader(w, r.Body, 2<<20)
		if readJSON(r, &req) != nil || len(req.PFX) > 1<<20 {
			httpErr(w, 400, "Ungültige Anfrage oder PFX größer als 1 MiB")
			return
		}
		var bundle []byte
		var err error
		c, bundle, err = parseWebPFX(req.Host, req.PFX, req.Password)
		if err != nil {
			httpErr(w, 400, "%v", err)
			return
		}
		preview = req.Preview
		if !preview {
			value = base64.StdEncoding.EncodeToString(s.seal(c.host + "\n" + string(bundle)))
			detail = c.host + " " + client.Fingerprint(c.pair.Leaf.Raw)
		}
	}
	s.webCertMu.Lock()
	defer s.webCertMu.Unlock()
	if c != nil && sameHost(c.host, s.PublicURL()) {
		httpErr(w, 400, "Einen anderen DNS-Namen als die Agent-Adresse verwenden")
		return
	}
	if preview {
		writeJSON(w, c.info())
		return
	}
	if _, err := s.db.Exec("INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", webCertKey, value); err != nil {
		httpErr(w, 500, "Zertifikat konnte nicht gespeichert werden")
		return
	}
	s.webCert.Store(c)
	s.audit(u.Name, "web_certificate", detail)
	writeJSON(w, c.info())
}
