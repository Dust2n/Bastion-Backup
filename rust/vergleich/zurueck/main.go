// vergleich spielt eine Exportdatei mit dem Go-Code von Bastion zurück. Der
// Go-Agent selbst kann das bei Ordnern nur über einen Server.
package main

import (
	"context"
	"fmt"
	"os"

	"bastion/internal/bundle"
	"bastion/internal/fsx"
	"bastion/internal/repo"
	"bastion/internal/transfer"
)

func main() {
	r, err := bundle.Open(os.Args[1], os.Getenv("BASTION_FILE_PASSPHRASE"))
	if err != nil {
		fmt.Fprintln(os.Stderr, "Fehler:", err)
		os.Exit(1)
	}
	c, bad := r.Client(""), 0
	for _, v := range r.Snapshot.Volumes {
		w := fsx.NewWriter(os.Args[2])
		w.Restricted = len(os.Args) < 4 // drittes Argument: alle Rechte
		st, err := transfer.RestoreVolume(context.Background(), func(ctx context.Context, id repo.ID) ([]byte, error) { return c.GetChunk(ctx, id) }, v, w, nil, nil)
		for _, e := range st.Errors {
			fmt.Fprintln(os.Stderr, "Fehler:", e)
		}
		bad += len(st.Errors)
		if err != nil {
			fmt.Fprintln(os.Stderr, "Fehler:", err)
			os.Exit(1)
		}
		fmt.Printf("%s: %d Dateien, %d MiB\n", v.Key, st.Files, st.Bytes>>20)
	}
	if bad > 0 {
		os.Exit(1)
	}
}
