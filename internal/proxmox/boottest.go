package proxmox

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"
	"time"
)

// Test guests have no NIC, including during early boot. Check qm's actual
// configuration before powering up, and check ownership again before removal.
func (b *build) checkTest(ctx context.Context, boot bool) error {
	if !b.opt.TestOnly || !b.created || !strings.HasPrefix(b.opt.Name, "btest-") {
		return errors.New("keine eigene Test-VM")
	}
	config, err := b.qm(ctx, "config", strconv.Itoa(b.id))
	if err != nil {
		return err
	}
	var name string
	for _, line := range strings.Split(config, "\n") {
		key, value, _ := strings.Cut(line, ":")
		if key == "name" {
			name = strings.TrimSpace(value)
		}
		if boot && strings.HasPrefix(key, "net") {
			return errors.New("Test-VM hat einen Netzwerkadapter")
		}
	}
	if name != b.opt.Name {
		return errors.New("Name der Test-VM stimmt nicht mehr überein")
	}
	return nil
}

func (b *build) CheckBoot(ctx context.Context) error {
	id := strconv.Itoa(b.id)
	if err := b.checkTest(ctx, true); err != nil {
		return err
	}
	if _, err := b.qm(ctx, "start", id); err != nil {
		return err
	}
	b.logf("Test-VM %s ohne Netzwerkkarten gestartet, warte auf QEMU-Gastagent", id)
	for {
		probe, cancel := context.WithTimeout(ctx, 10*time.Second)
		_, err := b.qm(probe, "guest", "cmd", id, "ping")
		cancel()
		if err == nil {
			return nil
		}
		if state, e := b.qm(ctx, "status", id); e == nil && strings.TrimSpace(state) == "status: stopped" {
			return errors.New("Test-VM wurde vor der Gast-Rückmeldung ausgeschaltet")
		}
		select {
		case <-ctx.Done():
			return fmt.Errorf("keine Antwort vom QEMU-Gastagent: %w", ctx.Err())
		case <-time.After(5 * time.Second):
		}
	}
}

func (b *build) RemoveTest(ctx context.Context) error {
	if err := b.checkTest(ctx, false); err != nil {
		return err
	}
	id := strconv.Itoa(b.id)
	state, err := b.qm(ctx, "status", id)
	if err != nil {
		return err
	}
	if strings.TrimSpace(state) != "status: stopped" {
		if _, err := b.qm(ctx, "stop", id); err != nil {
			return err
		}
	}
	if err := b.checkTest(ctx, false); err != nil {
		return err
	}
	// Never purge unrelated jobs or unreferenced volumes sharing a numeric ID.
	if _, err := b.qm(ctx, "destroy", id); err != nil {
		return err
	}
	b.created = false
	if b.isoPath != "" {
		if err := os.Remove(b.isoPath); err != nil && !os.IsNotExist(err) {
			return err
		}
	}
	return nil
}

func testCapacity(ram, need, free int64) error {
	if need <= 0 || free < need+(1<<30) {
		return errors.New("nicht genug Platz für alle Testplatten und 1 GiB Reserve")
	}
	info, err := os.ReadFile("/proc/meminfo")
	if err != nil {
		return err
	}
	for _, line := range strings.Split(string(info), "\n") {
		var kb int64
		if _, err := fmt.Sscanf(line, "MemAvailable: %d kB", &kb); err == nil {
			if kb*1024 < max(ram, 1<<30)+(1<<30) {
				return errors.New("nicht genug Arbeitsspeicher für Test-VM und 1 GiB Reserve")
			}
			return nil
		}
	}
	return errors.New("freier Arbeitsspeicher nicht ermittelbar")
}
