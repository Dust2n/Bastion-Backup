package server

import (
	"bytes"
	"fmt"
	"net/http"
	"path"
	"regexp"
	"strings"
	"sync"
	"unicode"

	"bastion"

	"github.com/yuin/goldmark"
	"github.com/yuin/goldmark/ast"
	"github.com/yuin/goldmark/extension"
	"github.com/yuin/goldmark/parser"
	"github.com/yuin/goldmark/renderer/html"
	"github.com/yuin/goldmark/text"
)

const manualSource = "https://github.com/Dust2n/Bastion-Backup/blob/main/"

var manual = sync.OnceValues(renderManual)

func handleManual(w http.ResponseWriter, r *http.Request, _ *user) {
	page, err := manual()
	if err != nil {
		httpErr(w, 500, "Handbuch: %v", err)
		return
	}
	writeJSON(w, map[string]string{"html": page})
}

// The lab reports at the end of the guides are of no use to an administrator.
var testReport = regexp.MustCompile(`(?m)^## Getestet`)

// manualFile reads a source file. A checkout on Windows has CRLF line ends.
func manualFile(name string) ([]byte, error) {
	src, err := bastion.Manual.ReadFile(name)
	return bytes.ReplaceAll(src, []byte("\r\n"), []byte("\n")), err
}

// renderManual joins the manual and its guides to one page. Every chapter
// is an h2; the title and the table of contents are left to the web UI.
func renderManual() (string, error) {
	var out bytes.Buffer
	src, err := manualFile("wiki.md")
	if err != nil {
		return "", err
	}
	_, body, ok := bytes.Cut(src, []byte("\n---\n"))
	if !ok {
		return "", fmt.Errorf("wiki.md: Inhaltsverzeichnis endet nicht mit ---")
	}
	if err := renderManualFile(&out, body, ""); err != nil {
		return "", err
	}
	for _, name := range bastion.ManualGuides {
		src, err := manualFile("docs/" + name + ".md")
		if err != nil {
			return "", err
		}
		if at := testReport.FindIndex(src); at != nil {
			src = src[:at[0]]
		}
		if err := renderManualFile(&out, src, name); err != nil {
			return "", err
		}
	}
	return out.String(), nil
}

func renderManualFile(out *bytes.Buffer, src []byte, guide string) error {
	// Raw HTML in the source is dropped: goldmark's default.
	md := goldmark.New(
		goldmark.WithExtensions(extension.Table),
		goldmark.WithParserOptions(parser.WithAutoHeadingID()),
		goldmark.WithRendererOptions(html.WithXHTML()),
	)
	ids := &manualIDs{prefix: strings.ToLower(guide), used: map[string]int{}}
	doc := md.Parser().Parse(text.NewReader(src), parser.WithContext(parser.NewContext(parser.WithIDs(ids))))
	err := ast.Walk(doc, func(n ast.Node, entering bool) (ast.WalkStatus, error) {
		if !entering {
			return ast.WalkContinue, nil
		}
		switch n := n.(type) {
		case *ast.Heading:
			if guide != "" {
				n.Level++
			}
		case *ast.Link:
			to := manualLink(string(n.Destination), guide)
			n.Destination = []byte(to)
			if !strings.HasPrefix(to, "#") {
				n.SetAttributeString("target", []byte("_blank"))
				n.SetAttributeString("rel", []byte("noreferrer"))
			}
		}
		return ast.WalkContinue, nil
	})
	if err != nil {
		return err
	}
	return md.Renderer().Render(out, src, doc)
}

// manualLink turns a link between the files into one within the web UI.
func manualLink(to, guide string) string {
	if strings.Contains(to, "://") {
		return to
	}
	file, anchor, _ := strings.Cut(to, "#")
	if file != "" {
		dir := ""
		if guide != "" {
			dir = "docs"
		}
		file = path.Join(dir, file)
		guide = ""
		for _, g := range bastion.ManualGuides {
			if file == "docs/"+g+".md" {
				guide = g
			}
		}
		if guide == "" && file != "wiki.md" {
			return manualSource + file
		}
	}
	prefix := strings.ToLower(guide)
	if prefix != "" && anchor != "" {
		prefix += "-"
	}
	return "#Handbuch/" + prefix + anchor
}

// manualIDs names headings like GitHub does, so that the same links work in
// both places. Headings of a guide carry its name: some occur in several.
type manualIDs struct {
	prefix string
	used   map[string]int
}

func (m *manualIDs) Generate(value []byte, _ ast.NodeKind) []byte {
	id := manualSlug(string(value))
	if m.prefix != "" {
		if len(m.used) == 0 {
			id = m.prefix
		} else {
			id = m.prefix + "-" + id
		}
	}
	n := m.used[id]
	m.used[id]++
	if n > 0 {
		id = fmt.Sprintf("%s-%d", id, n)
	}
	return []byte(id)
}

func (m *manualIDs) Put([]byte) {}

func manualSlug(s string) string {
	return strings.Map(func(r rune) rune {
		switch {
		case r == ' ':
			return '-'
		case r == '-' || r == '_' || unicode.IsLetter(r) || unicode.IsDigit(r):
			return unicode.ToLower(r)
		}
		return -1
	}, strings.TrimSpace(s))
}
