//go:build linux

package hwinfo

import (
	"bufio"
	"os"
	"strconv"
	"strings"
)

func read(p string) string {
	b, _ := os.ReadFile(p)
	return strings.TrimSpace(string(b))
}

func collect() Hardware {
	dmi := "/sys/class/dmi/id/"
	h := Hardware{
		Manufacturer: read(dmi + "sys_vendor"), Model: read(dmi + "product_name"),
		Serial: read(dmi + "product_serial"), UUID: strings.ToUpper(read(dmi + "product_uuid")),
		BIOS:     strings.Join(strings.Fields(read(dmi+"bios_vendor")+" "+read(dmi+"bios_version")+" "+read(dmi+"bios_date")), " "),
		Firmware: "bios",
	}
	if v := read(dmi + "product_version"); h.Model != "" && v != "" && !strings.Contains(h.Model, v) && clean(v) != "" && Virtual(h.Manufacturer, h.Model) == "" {
		h.Model += " " + v
	}
	if _, err := os.Stat("/sys/firmware/efi"); err == nil {
		h.Firmware = "uefi"
	}
	if f, err := os.Open("/proc/cpuinfo"); err == nil {
		sc := bufio.NewScanner(f)
		for sc.Scan() {
			k, v, ok := strings.Cut(sc.Text(), ":")
			k = strings.TrimSpace(k)
			if ok && h.CPU == "" && (k == "model name" || k == "Model" || k == "Hardware") {
				h.CPU = strings.TrimSpace(v)
			}
			if ok && k == "processor" {
				h.Threads++
			}
		}
		f.Close()
	}
	if f, err := os.Open("/proc/meminfo"); err == nil {
		sc := bufio.NewScanner(f)
		for sc.Scan() {
			if fs := strings.Fields(sc.Text()); len(fs) >= 2 && fs[0] == "MemTotal:" {
				kb, _ := strconv.ParseInt(fs[1], 10, 64)
				h.Memory = kb << 10
				break
			}
		}
		f.Close()
	}
	return h
}

// Environment names the operating system: distribution and kernel.
func Environment() string {
	name := "Linux"
	if b, err := os.ReadFile("/etc/os-release"); err == nil {
		for _, l := range strings.Split(string(b), "\n") {
			if v, ok := strings.CutPrefix(l, "PRETTY_NAME="); ok {
				name = strings.Trim(v, `"`)
			}
		}
	}
	if k := read("/proc/sys/kernel/osrelease"); k != "" {
		name += " · Kernel " + k
	}
	return name
}
