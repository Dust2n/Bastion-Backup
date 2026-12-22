package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"log"
	"os"
	"os/signal"
	"strings"

	"bastion/internal/agent"
	"bastion/internal/bundle"
	"bastion/internal/layout"
	"bastion/internal/proto"
	"bastion/internal/tui"
)

type list []string

func (l *list) String() string     { return strings.Join(*l, ", ") }
func (l *list) Set(v string) error { *l = append(*l, v); return nil }

func fatal(err error) {
	fmt.Fprintln(os.Stderr, "\nFehler:", err)
	os.Exit(1)
}

// passphrase asks for the password of an export file, twice for a new one.
func passphrase(twice bool, more func(*tui.Screen) error) (string, error) {
	pass := os.Getenv("BASTION_FILE_PASSPHRASE")
	if pass != "" && more == nil {
		return pass, nil
	}
	sc, err := tui.Open("Bastion Sicherung ohne Server")
	if err != nil {
		return "", fmt.Errorf("Eingabe nicht möglich (%v). Passwort über die Umgebungsvariable BASTION_FILE_PASSPHRASE und Zielordner mit --to angeben", err)
	}
	defer sc.Close()
	if more != nil {
		if err := more(sc); err != nil {
			return "", err
		}
	}
	for pass == "" {
		lines := []string{"Das Passwort verschlüsselt die Datei.", "Ohne das Passwort lässt sie sich nicht wiederherstellen."}
		if !twice {
			lines = nil
		}
		v, ok := sc.Input("Exportdatei", lines, "Passwort:", "", true)
		if !ok {
			return "", errors.New("abgebrochen")
		}
		if twice {
			if len([]rune(v)) < bundle.MinPassphrase {
				sc.Message("Zu kurz", []string{fmt.Sprintf("Mindestens %d Zeichen.", bundle.MinPassphrase)}, true, 0)
				continue
			}
			again, ok := sc.Input("Exportdatei", nil, "Passwort wiederholen:", "", true)
			if !ok {
				return "", errors.New("abgebrochen")
			}
			if again != v {
				sc.Message("Verschieden", []string{"Die beiden Eingaben stimmen nicht überein."}, true, 0)
				continue
			}
		}
		pass = v
	}
	return pass, nil
}

func backupFile(args []string) {
	fs := flag.NewFlagSet("backup-file", flag.ExitOnError)
	to := fs.String("to", "", "Zielordner, zum Beispiel auf einer USB-Platte")
	var paths list
	fs.Var(&paths, "path", "nur diesen Ordner oder diese Datei sichern (mehrfach möglich)")
	fs.Parse(args)
	var more func(*tui.Screen) error
	if *to == "" {
		more = func(sc *tui.Screen) error {
			v, ok := sc.Input("Sicherung ohne Server", []string{"Gesichert wird das ganze System.", "Zielordner, zum Beispiel E:\\ oder /mnt/usb"}, "Ordner:", "", false)
			if !ok || v == "" {
				return errors.New("abgebrochen")
			}
			*to = v
			return nil
		}
	}
	pass, err := passphrase(true, more)
	if err != nil {
		fatal(err)
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	defer stop()
	last := -1
	file, err := agent.BackupToFile(ctx, *to, pass, paths, log.New(os.Stdout, "", 0), func(p proto.Progress) {
		if p.Bytes > 0 && int(p.Percent) != last {
			last = int(p.Percent)
			fmt.Printf("  %3.0f %%  %s gelesen, %d Dateien\n", p.Percent, layout.Human(p.Bytes), p.Files)
		}
	})
	if err != nil {
		fatal(err)
	}
	fmt.Println("\nFertig:", file)
}

func checkFile(args []string) {
	if len(args) != 1 {
		fatal(errors.New("bastion-agent check-file DATEI"))
	}
	pass, err := passphrase(false, nil)
	if err != nil {
		fatal(err)
	}
	last := -1
	what, err := agent.CheckFile(args[0], pass, func(done, total int) {
		if p := done * 10 / total; p != last {
			last = p
			fmt.Printf("  %d %%\n", p*10)
		}
	})
	if err != nil {
		fatal(err)
	}
	fmt.Println("In Ordnung:", what)
}
