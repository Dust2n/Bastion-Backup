package proxmox

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"
	"time"

	"bastion/internal/layout"
)

// memReserve stays free on the host for itself and its other guests.
const memReserve = 1 << 30

type hostMemory struct{ total, avail, swapFree int64 }

// memory reads the memory of the host from /proc/meminfo.
func (h *Host) memory() (hostMemory, error) {
	p := h.MemInfo
	if p == "" {
		p = "/proc/meminfo"
	}
	data, err := os.ReadFile(p)
	if err != nil {
		return hostMemory{}, fmt.Errorf("freier Arbeitsspeicher nicht ermittelbar: %w", err)
	}
	var m hostMemory
	seen := false
	for _, line := range strings.Split(string(data), "\n") {
		key, rest, ok := strings.Cut(line, ":")
		if !ok {
			continue
		}
		f := strings.Fields(rest)
		if len(f) == 0 {
			continue
		}
		kb, err := strconv.ParseInt(f[0], 10, 64)
		if err != nil {
			continue
		}
		switch key {
		case "MemTotal":
			m.total = kb << 10
		case "MemAvailable":
			m.avail, seen = kb<<10, true
		case "SwapFree":
			m.swapFree = kb << 10
		}
	}
	if !seen {
		return hostMemory{}, errors.New("freier Arbeitsspeicher nicht ermittelbar")
	}
	return m, nil
}

// checkMemory reports when a VM with ram bytes of memory does not fit into
// the free memory of the host and the reserve: QEMU then does not start
// ("Cannot allocate memory") or the OOM killer stops a VM later.
func (h *Host) checkMemory(ram int64) error {
	m, err := h.memory()
	if err != nil {
		return err
	}
	free := m.avail + m.swapFree
	if ram+memReserve <= free {
		return nil
	}
	return fmt.Errorf("zu wenig Arbeitsspeicher auf dem Proxmox-Host: die VM braucht %s, frei sind %s von %s und 1 GiB bleibt für den Host. "+
		"Arbeitsspeicher der VM auf höchstens %s verringern oder andere VMs auf dem Host stoppen",
		layout.Human(ram), layout.Human(free), layout.Human(m.total), layout.Human(max(0, free-memReserve)>>20<<20))
}

// vmMemory is the memory the VM gets in qm create.
func vmMemory(vm int64) int64 {
	if vm < 256<<20 {
		return 1 << 30
	}
	return vm
}

// start starts the VM. qm itself reports a failed start only as "QEMU
// exited with code 1"; the reason (kvm: cannot set up guest memory …) is in
// the Proxmox task log, so it is added to the error.
func (b *build) start(ctx context.Context) error {
	id := strconv.Itoa(b.id)
	since := time.Now().Add(-5 * time.Second)
	_, err := b.qm(ctx, "start", id)
	if err == nil {
		return nil
	}
	if why := b.h.taskReason(ctx, "qmstart", id, since); why != "" && !strings.Contains(err.Error(), why) {
		err = fmt.Errorf("%w (Proxmox-Tasklog: %s)", err, why)
	}
	return err
}

// taskReason returns the end of the log of the newest failed task of the
// type for the VM that started after since, or "".
func (h *Host) taskReason(ctx context.Context, typ, vmid string, since time.Time) string {
	ctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	out, err := h.Run(ctx, "pvenode", "task", "list", "--vmid", vmid, "--typefilter", typ, "--limit", "1", "--output-format", "json")
	if err != nil {
		return ""
	}
	var tasks []struct {
		UPID      string `json:"upid"`
		Status    string `json:"status"`
		StartTime int64  `json:"starttime"`
	}
	if json.Unmarshal([]byte(out), &tasks) != nil || len(tasks) == 0 {
		return ""
	}
	t := tasks[0]
	if t.UPID == "" || t.Status == "OK" || t.StartTime < since.Unix() {
		return ""
	}
	log, err := h.Run(ctx, "pvenode", "task", "log", t.UPID)
	if err != nil {
		return ""
	}
	return taskLogReason(log)
}

// taskLogReason keeps the last lines of a task log before its final
// "TASK ERROR" line, which qm already reports itself.
func taskLogReason(log string) string {
	var lines []string
	for _, l := range strings.Split(log, "\n") {
		l = strings.TrimSpace(l)
		if l == "" || strings.HasPrefix(l, "TASK ERROR:") || l == "TASK OK" {
			continue
		}
		lines = append(lines, l)
	}
	if len(lines) > 3 {
		lines = lines[len(lines)-3:]
	}
	s := []rune(strings.Join(lines, "; "))
	if len(s) > 400 {
		return string(s[:400]) + " …"
	}
	return string(s)
}
