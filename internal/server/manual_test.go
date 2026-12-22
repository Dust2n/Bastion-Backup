package server

import (
	"encoding/json"
	"html"
	"net/http/httptest"
	"net/url"
	"os"
	"regexp"
	"strings"
	"testing"

	"bastion"
)

// Every link must lead somewhere, in the web UI as well as on GitHub, and
// the table of contents that only GitHub shows must list every chapter.
func TestManualLinks(t *testing.T) {
	page, err := renderManual()
	if err != nil {
		t.Fatal(err)
	}
	ids := map[string]bool{}
	for _, m := range regexp.MustCompile(`<h[1-6] id="([^"]+)"`).FindAllStringSubmatch(page, -1) {
		if ids[m[1]] {
			t.Errorf("Sprungmarke doppelt: %s", m[1])
		}
		ids[m[1]] = true
	}
	links := regexp.MustCompile(`href="([^"]+)"`).FindAllStringSubmatch(page, -1)
	if len(links) < 20 || len(ids) < 60 {
		t.Fatalf("Handbuch unvollständig: %d Verweise, %d Überschriften", len(links), len(ids))
	}
	for _, m := range links {
		to, err := url.PathUnescape(html.UnescapeString(m[1]))
		if err != nil {
			t.Fatal(err)
		}
		if at, ok := strings.CutPrefix(to, "#Handbuch/"); ok && !ids[at] {
			t.Errorf("Verweis ins Leere: %s", to)
		}
	}
	src, _ := bastion.Manual.ReadFile("wiki.md")
	contents, _, _ := strings.Cut(string(src), "\n---\n")
	number := regexp.MustCompile(`^\d+\. `)
	for _, m := range regexp.MustCompile(`(?m)^## (.+)$`).FindAllStringSubmatch(string(src), -1) {
		if !strings.Contains(contents, "["+number.ReplaceAllString(m[1], "")+"](#"+manualSlug(m[1])+")") {
			t.Errorf("Kapitel fehlt im Inhaltsverzeichnis: %s", m[1])
		}
	}
	for _, name := range []string{"README.md", "README.en.md"} {
		readme, err := os.ReadFile("../../" + name)
		if err != nil {
			t.Fatal(err)
		}
		for _, m := range regexp.MustCompile(`\(wiki\.md#([^)]+)\)`).FindAllStringSubmatch(string(readme), -1) {
			if !ids[m[1]] {
				t.Errorf("%s: Verweis ins Leere: %s", name, m[1])
			}
		}
	}
	if strings.Contains(page, "<h1") || strings.Contains(page, "<!-- raw HTML omitted") {
		t.Error("Handbuch enthält h1 oder verworfenes HTML")
	}
}

func TestManualLink(t *testing.T) {
	for _, c := range [][3]string{
		{"#löschschutz", "", "#Handbuch/löschschutz"},
		{"docs/VMWARE.md", "", "#Handbuch/vmware"},
		{"PROXMOX.md", "WIEDERHERSTELLUNG", "#Handbuch/proxmox"},
		{"../wiki.md#rollen", "VMWARE", "#Handbuch/rollen"},
		{"#sichern", "VMWARE", "#Handbuch/vmware-sichern"},
		{"docs/ENTWICKLUNG.md", "", manualSource + "docs/ENTWICKLUNG.md"},
		{"https://firma.example/a", "", "https://firma.example/a"},
	} {
		if got := manualLink(c[0], c[1]); got != c[2] {
			t.Errorf("%s in %q: %s statt %s", c[0], c[1], got, c[2])
		}
	}
}

func TestManualNeedsLogin(t *testing.T) {
	s := testServer(t)
	w := httptest.NewRecorder()
	s.Handler().ServeHTTP(w, httptest.NewRequest("GET", "/api/manual", nil))
	if w.Code != 401 {
		t.Fatalf("ohne Anmeldung: %d", w.Code)
	}
	w = httptest.NewRecorder()
	handleManual(w, httptest.NewRequest("GET", "/api/manual", nil), &user{Role: "viewer"})
	var got struct{ HTML string }
	if err := json.Unmarshal(w.Body.Bytes(), &got); err != nil || !strings.Contains(got.HTML, `<h2 id="im-notfall">`) {
		t.Fatalf("Antwort: %v %.200s", err, w.Body)
	}
}
