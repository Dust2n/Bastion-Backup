package server

import (
	"bytes"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/json"
	"math/big"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"software.sslmate.com/src/go-pkcs12"
)

func TestWebCertificate(t *testing.T) {
	s := testServer(t)
	host := "backup.example.test"
	issue := func(n int64, parent *x509.Certificate, signer *ecdsa.PrivateKey, usage x509.ExtKeyUsage, end time.Time) (*x509.Certificate, *ecdsa.PrivateKey) {
		key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
		if err != nil {
			t.Fatal(err)
		}
		c := &x509.Certificate{SerialNumber: big.NewInt(n), Subject: pkix.Name{CommonName: big.NewInt(n).String()}, BasicConstraintsValid: true, NotBefore: time.Now().Add(-2 * time.Hour), NotAfter: end, IsCA: n < 3}
		if parent == nil {
			parent = c
			signer = key
		}
		if !c.IsCA {
			c.DNSNames = []string{host}
			c.ExtKeyUsage = []x509.ExtKeyUsage{usage}
		}
		der, err := x509.CreateCertificate(rand.Reader, c, parent, &key.PublicKey, signer)
		if err != nil {
			t.Fatal(err)
		}
		cert, err := x509.ParseCertificate(der)
		if err != nil {
			t.Fatal(err)
		}
		return cert, key
	}
	end := time.Now().Add(time.Hour)
	root, rk := issue(1, nil, nil, 0, end)
	inter, ik := issue(2, root, rk, 0, end)
	leaf, key := issue(3, inter, ik, x509.ExtKeyUsageServerAuth, end)
	encode := func(c *x509.Certificate, k *ecdsa.PrivateKey) []byte {
		data, err := pkcs12.Modern.Encode(k, c, []*x509.Certificate{root, inter}, "pass")
		if err != nil {
			t.Fatal(err)
		}
		return data
	}
	data := encode(leaf, key)
	call := func(method, name, pw string, preview bool, code int) {
		body, _ := json.Marshal(map[string]any{"host": name, "password": pw, "preview": preview, "pfx": data})
		req := httptest.NewRequest(method, "https://localhost/api/settings/web-certificate", bytes.NewReader(body))
		w := httptest.NewRecorder()
		s.handleWebCertificate(w, req, &user{Name: "test"})
		if w.Code != code || strings.Contains(w.Body.String(), "PRIVATE KEY") {
			t.Fatalf("%d: %s", w.Code, w.Body.String())
		}
	}
	call("POST", host, "pass", true, 200)
	if s.webCert.Load() != nil {
		t.Fatal("preview changed server")
	}
	s.setSetting("public_url", "https://"+host+":8443")
	call("POST", host, "pass", false, 400)
	s.setSetting("public_url", "https://192.0.2.1:8443")
	call("POST", host, "pass", false, 200)
	call("POST", host, "wrong", false, 400)
	call("POST", "other.example.test", "pass", false, 400)
	if s.webCert.Load() == nil {
		t.Fatal("lost certificate")
	}
	s.webCert.Store(nil)
	if err := s.loadWebCertificate(); err != nil {
		t.Fatal(err)
	}
	srv := httptest.NewUnstartedServer(s.Handler())
	srv.TLS = &tls.Config{GetCertificate: s.getCertificate, Certificates: []tls.Certificate{s.tlsCert}}
	srv.StartTLS()
	defer srv.Close()
	pool := x509.NewCertPool()
	pool.AddCert(root)
	conn, err := tls.Dial("tcp", srv.Listener.Addr().String(), &tls.Config{ServerName: host, RootCAs: pool})
	if err != nil {
		t.Fatal(err)
	}
	if len(conn.ConnectionState().PeerCertificates) != 2 {
		t.Error("wrong chain")
	}
	conn.Close()
	for _, name := range []string{"", "agent.example.test"} {
		cert, _ := s.getCertificate(&tls.ClientHelloInfo{ServerName: name})
		if cert != &s.tlsCert {
			t.Error("agent pin changed")
		}
	}
	call("DELETE", "", "", false, 200)
	if err := s.loadWebCertificate(); err != nil || s.webCert.Load() != nil {
		t.Fatal("remove failed")
	}
	expired, ek := issue(4, inter, ik, x509.ExtKeyUsageServerAuth, time.Now().Add(-time.Hour))
	client, ck := issue(5, inter, ik, x509.ExtKeyUsageClientAuth, end)
	for _, invalid := range [][]byte{encode(expired, ek), encode(client, ck), encode(leaf, ck)} {
		if _, _, err := parseWebPFX(host, invalid, "pass"); err == nil {
			t.Error("invalid certificate accepted")
		}
	}
}
