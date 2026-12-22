package server

import (
	"errors"
	"os"
	"strconv"
	"strings"
	"time"
)

func readLoad() (loadReading, error) {
	var out loadReading
	stat, err := os.ReadFile("/proc/stat")
	if err != nil {
		return out, err
	}
	mem, err := os.ReadFile("/proc/meminfo")
	if err != nil {
		return out, err
	}
	dev, err := os.ReadFile("/proc/net/dev")
	if err != nil {
		return out, err
	}
	out.at = time.Now()
	var ok bool
	if out.cpuBusy, out.cpuTotal, ok = parseCPU(string(stat)); !ok {
		return out, errors.New("/proc/stat nicht lesbar")
	}
	if out.ramUsed, out.ramTotal, ok = parseMemory(string(mem)); !ok {
		return out, errors.New("/proc/meminfo nicht lesbar")
	}
	out.tx, out.rx = parseNetwork(string(dev), func(name string) bool {
		_, err := os.Stat("/sys/class/net/" + name + "/device")
		return err == nil
	})
	return out, nil
}

// parseCPU adds up the first line of /proc/stat: user nice system idle
// iowait irq softirq steal. Guest time is already part of user.
func parseCPU(stat string) (busy, total uint64, ok bool) {
	line, _, _ := strings.Cut(stat, "\n")
	f := strings.Fields(line)
	if len(f) < 5 || f[0] != "cpu" {
		return 0, 0, false
	}
	for i, v := range f[1:min(len(f), 9)] {
		n, err := strconv.ParseUint(v, 10, 64)
		if err != nil {
			return 0, 0, false
		}
		total += n
		if i != 3 && i != 4 {
			busy += n
		}
	}
	return busy, total, true
}

// totalMemory returns the size of the main memory, 0 if unknown.
func totalMemory() int64 {
	b, _ := os.ReadFile("/proc/meminfo")
	_, total, _ := parseMemory(string(b))
	return total
}

// parseMemory reads /proc/meminfo. Caches count as free, the system gives
// them back when a program needs the memory.
func parseMemory(info string) (used, total int64, ok bool) {
	value := func(key string) int64 {
		for _, line := range strings.Split(info, "\n") {
			if rest, found := strings.CutPrefix(line, key+":"); found {
				if f := strings.Fields(rest); len(f) > 0 {
					n, _ := strconv.ParseInt(f[0], 10, 64)
					return n * 1024
				}
			}
		}
		return 0
	}
	total = value("MemTotal")
	available := value("MemAvailable")
	if total <= 0 || available > total {
		return 0, 0, false
	}
	return total - available, total, true
}

// parseNetwork adds up the network cards of /proc/net/dev. Bridges, bonds
// and VLANs carry the same traffic again and are left out; only when there
// is no real card (container) everything except lo counts.
func parseNetwork(dev string, real func(name string) bool) (tx, rx uint64) {
	var allTX, allRX uint64
	found := false
	for _, line := range strings.Split(dev, "\n") {
		name, rest, ok := strings.Cut(line, ":")
		f := strings.Fields(rest)
		if name = strings.TrimSpace(name); !ok || len(f) < 9 || name == "lo" {
			continue
		}
		in, err1 := strconv.ParseUint(f[0], 10, 64)
		out, err2 := strconv.ParseUint(f[8], 10, 64)
		if err1 != nil || err2 != nil {
			continue
		}
		allRX, allTX = allRX+in, allTX+out
		if real(name) {
			found = true
			rx, tx = rx+in, tx+out
		}
	}
	if !found {
		return allTX, allRX
	}
	return tx, rx
}
