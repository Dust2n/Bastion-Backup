package repo

import (
	"errors"
	"io"
	"strings"
	"testing"
)

// endless repeats a piece of JSON for ever.
type endless struct {
	s string
	n int
}

func (e *endless) Read(p []byte) (int, error) {
	for i := range p {
		p[i] = e.s[e.n%len(e.s)]
		e.n++
	}
	return len(p), nil
}

func TestReadTreeLimit(t *testing.T) {
	defer func(n int64) { MaxNode = n }(MaxNode)
	MaxNode = 4 << 20
	for _, forged := range []io.Reader{
		io.MultiReader(strings.NewReader(`{"p":"`), &endless{s: "a"}),
		io.MultiReader(strings.NewReader(`{"p":"x","unbekannt":[`), &endless{s: "1,"}),
	} {
		if err := ReadTree(forged, func(*Node) error { return nil }); !errors.Is(err, ErrNodeTooLarge) {
			t.Errorf("endloser Eintrag: %v", err)
		}
	}
	// many small nodes together may be larger than the limit
	n := 0
	many := strings.Repeat(`{"p":"`+strings.Repeat("a", 1000)+`","t":"file"}`+"\n", 10000)
	if err := ReadTree(strings.NewReader(many), func(*Node) error { n++; return nil }); err != nil || n != 10000 {
		t.Errorf("%d Einträge, %v", n, err)
	}
}
