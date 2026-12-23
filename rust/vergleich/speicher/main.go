// Schreibt und prüft einen Blockspeicher mit dem Go-Code. Gegenstück zu
// core/examples/speicher.rs für den Kreuztest.
package main

import (
	"bytes"
	"fmt"
	"os"
	"strconv"
	"time"

	"bastion/internal/repo"
)

func chunk(i int) []byte {
	var b []byte
	for n := range i % 90 {
		h := repo.Hash(fmt.Appendf(nil, "%d %d", i, n))
		b = append(b, h[:]...)
	}
	return append(b, bytes.Repeat([]byte("x"), i%5000)...)
}

func check(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "FEHLER:", err)
		os.Exit(1)
	}
}

func main() {
	from, _ := strconv.Atoi(os.Args[3])
	to, _ := strconv.Atoi(os.Args[4])
	s, err := repo.Open(os.Args[2], bytes.Repeat([]byte{7}, 32))
	check(err)
	live := map[repo.ID]struct{}{}
	for i := from; i < to; i++ {
		switch os.Args[1] {
		case "schreiben", "abbrechen":
			_, err := s.Put(chunk(i))
			check(err)
		case "prüfen":
			b, err := s.Get(repo.Hash(chunk(i)))
			check(err)
			if !bytes.Equal(b, chunk(i)) {
				check(fmt.Errorf("Block %d", i))
			}
		default:
			live[repo.Hash(chunk(i))] = struct{}{}
		}
	}
	if os.Args[1] == "abbrechen" {
		check(s.Flush())
		os.Exit(0)
	}
	if os.Args[1] == "aufräumen" {
		st, err := s.Compact(live, time.Now())
		check(err)
		fmt.Printf("%+v\n", st)
	}
	n, size := s.Stats()
	fmt.Printf("(%d, %d)\n", n, size)
	check(s.Close())
	if len(os.Args) > 5 {
		check(s.SaveIndexCache())
	}
}
