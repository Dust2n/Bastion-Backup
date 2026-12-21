package server

import "testing"

func TestParseLoad(t *testing.T) {
	busy, total, ok := parseCPU("cpu  100 5 45 700 50 10 15 75 30 0\ncpu0 1 1 1 1\n")
	if !ok || busy != 250 || total != 1000 {
		t.Fatalf("CPU: %d von %d (%v)", busy, total, ok)
	}
	if _, _, ok := parseCPU("intr 5\n"); ok {
		t.Fatal("unbekanntes Format angenommen")
	}
	used, ram, ok := parseMemory("MemTotal:       1000 kB\nMemFree:  100 kB\nMemAvailable:    400 kB\n")
	if !ok || used != 600*1024 || ram != 1000*1024 {
		t.Fatalf("RAM: %d von %d (%v)", used, ram, ok)
	}
	dev := `Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 900 1 0 0 0 0 0 0 900 1 0 0 0 0 0 0
  eth0: 100 1 0 0 0 0 0 0 40 1 0 0 0 0 0 0
   br0:100 1 0 0 0 0 0 0 40 1 0 0 0 0 0 0
`
	if tx, rx := parseNetwork(dev, func(n string) bool { return n == "eth0" }); tx != 40 || rx != 100 {
		t.Fatalf("Netz: tx %d rx %d", tx, rx)
	}
	if tx, rx := parseNetwork(dev, func(string) bool { return false }); tx != 80 || rx != 200 {
		t.Fatalf("Netz im Container: tx %d rx %d", tx, rx)
	}
	if v, err := readLoad(); err != nil || v.ramTotal <= 0 || v.cpuTotal == 0 {
		t.Fatalf("dieser Rechner: %+v %v", v, err)
	}
}
