// Package vmware backs up the virtual machines of a VMware ESXi host (or a
// vCenter) through the vSphere API, without software on the host itself.
// An agent elsewhere in the network does the work for it ("proxy").
//
// A backup of a VM works like this:
//  1. List returns the VMs and their hardware settings, mapped onto the
//     types of package hyperv, so that the existing restore onto Hyper-V
//     or Proxmox VE works for them as well.
//  2. Checkpoint takes a VMware snapshot without memory. If VMware Tools
//     run in the guest, the file systems are quiesced (Windows: VSS), and
//     the backup is application consistent, otherwise crash consistent.
//  3. The frozen disks are read: of a running VM over a helper VM that is
//     exported over NFC (export.go), with a temporary copy on the datastore
//     as fallback; of a VM that is off directly over HTTPS. Changed Block
//     Tracking (switched on by the first backup) tells the copy and the
//     direct read which areas are in use. VMs with snapshots of their own
//     are refused: their disks are chains of delta files.
//  4. Release deletes the snapshot; ESXi merges the delta files back while
//     the VM keeps running.
package vmware

import (
	"context"
	"crypto/sha256"
	"crypto/x509"
	"encoding/hex"
	"errors"
	"fmt"
	"net/url"
	"reflect"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/vmware/govmomi/session"
	"github.com/vmware/govmomi/view"
	"github.com/vmware/govmomi/vim25"
	"github.com/vmware/govmomi/vim25/mo"
	"github.com/vmware/govmomi/vim25/soap"
	"github.com/vmware/govmomi/vim25/types"

	"bastion/internal/hyperv"
)

// Conn is the address of an ESXi host or vCenter and the account used.
type Conn struct {
	Host     string `json:"host"` // name or address, optionally with :port
	User     string `json:"user"`
	Password string `json:"password,omitempty"`
	// Thumbprint is the SHA-256 of the host's certificate (hex). Empty:
	// any certificate is accepted and the one seen is reported, so that it
	// can be pinned from then on.
	Thumbprint string `json:"thumbprint,omitempty"`
}

// Host is an ESXi host or vCenter whose VMs are backed up.
type Host struct {
	Conn Conn

	mu   sync.Mutex
	seen string
}

func New(c Conn) *Host { return &Host{Conn: c} }

// Seen is the thumbprint of the certificate seen at the last connection.
func (h *Host) Seen() string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.seen
}

// NormThumbprint brings a thumbprint into the form used here (lower case
// hex without separators).
func NormThumbprint(s string) string {
	s = strings.ToLower(strings.TrimSpace(s))
	return strings.NewReplacer(":", "", " ", "", "-", "").Replace(s)
}

type session_ struct {
	c      *vim25.Client
	logout func()
}

// ErrUnconfirmed: the certificate of the host was read, but nobody has
// confirmed it yet.
var ErrUnconfirmed = errors.New("Zertifikat des Hosts noch nicht bestätigt")

// login opens a session. The caller must call logout. The password is only
// sent to a host whose certificate is known; without a thumbprint the
// connection ends after the TLS handshake (see Seen).
func (h *Host) login(ctx context.Context) (*session_, error) {
	if strings.TrimSpace(h.Conn.Host) == "" {
		return nil, errors.New("kein VMware-Host angegeben")
	}
	u, err := soap.ParseURL(h.Conn.Host)
	if err != nil || u == nil {
		return nil, fmt.Errorf("Adresse %q ungültig", h.Conn.Host)
	}
	u.User = nil
	sc := soap.NewClient(u, true)
	want := NormThumbprint(h.Conn.Thumbprint)
	sc.DefaultTransport().TLSClientConfig.VerifyPeerCertificate = func(raw [][]byte, _ [][]*x509.Certificate) error {
		if len(raw) == 0 {
			return errors.New("der Host zeigt kein Zertifikat")
		}
		sum := sha256.Sum256(raw[0])
		fp := hex.EncodeToString(sum[:])
		h.mu.Lock()
		h.seen = fp
		h.mu.Unlock()
		if want == "" {
			return ErrUnconfirmed
		}
		if fp != want {
			return fmt.Errorf("das Zertifikat des Hosts hat sich geändert (SHA-256 %s, erwartet %s): Host in Bastion neu bestätigen", fp, want)
		}
		return nil
	}
	sc.Timeout = 10 * time.Minute
	vc, err := vim25.NewClient(ctx, sc)
	if errors.Is(err, ErrUnconfirmed) {
		return nil, ErrUnconfirmed
	}
	if err != nil {
		return nil, fmt.Errorf("%s nicht erreichbar: %w", h.Conn.Host, err)
	}
	m := session.NewManager(vc)
	if err := m.Login(ctx, url.UserPassword(h.Conn.User, h.Conn.Password)); err != nil {
		if soap.IsSoapFault(err) {
			return nil, fmt.Errorf("Anmeldung an %s als %s fehlgeschlagen (Benutzer/Passwort prüfen)", h.Conn.Host, h.Conn.User)
		}
		return nil, fmt.Errorf("Anmeldung an %s: %w", h.Conn.Host, err)
	}
	return &session_{c: vc, logout: func() {
		lctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		m.Logout(lctx)
	}}, nil
}

// About describes the host: product, version and build, e.g.
// "VMware ESXi 7.0.3 build-21686933".
func (h *Host) About(ctx context.Context) (string, error) {
	s, err := h.login(ctx)
	if err != nil {
		return "", err
	}
	defer s.logout()
	return s.c.ServiceContent.About.FullName, nil
}

var vmProps = []string{"name", "config", "runtime.powerState", "guest.toolsRunningStatus", "snapshot"}

func (s *session_) vms(ctx context.Context) ([]mo.VirtualMachine, error) {
	m := view.NewManager(s.c)
	v, err := m.CreateContainerView(ctx, s.c.ServiceContent.RootFolder, []string{"VirtualMachine"}, true)
	if err != nil {
		return nil, err
	}
	defer v.Destroy(context.WithoutCancel(ctx))
	var vms []mo.VirtualMachine
	if err := v.Retrieve(ctx, []string{"VirtualMachine"}, vmProps, &vms); err != nil {
		return nil, err
	}
	return vms, nil
}

// List returns the VMs of the host (templates left out).
func (h *Host) List(ctx context.Context) ([]hyperv.VM, error) {
	s, err := h.login(ctx)
	if err != nil {
		return nil, err
	}
	defer s.logout()
	mvs, err := s.vms(ctx)
	if err != nil {
		return nil, err
	}
	var out []hyperv.VM
	for _, m := range mvs {
		if m.Config == nil || m.Config.Template || strings.HasPrefix(m.Name, helperPrefix) {
			continue // helper VMs of a running backup
		}
		vm, _ := vmFromConfig(m.Name, m.Config, m.Runtime.PowerState)
		out = append(out, vm)
	}
	sort.Slice(out, func(i, j int) bool { return strings.ToLower(out[i].Name) < strings.ToLower(out[j].Name) })
	return out, nil
}

// SkippedDisks names the disks that a snapshot does not cover and that are
// therefore not backed up: independent disks and raw device mappings.
func (h *Host) SkippedDisks(ctx context.Context, vm hyperv.VM) []string {
	s, err := h.login(ctx)
	if err != nil {
		return nil
	}
	defer s.logout()
	m, err := s.find(ctx, vm)
	if err != nil || m.Config == nil {
		return nil
	}
	_, skipped := vmFromConfig(m.Name, m.Config, m.Runtime.PowerState)
	return skipped
}

func (s *session_) find(ctx context.Context, vm hyperv.VM) (*mo.VirtualMachine, error) {
	mvs, err := s.vms(ctx)
	if err != nil {
		return nil, err
	}
	for i, m := range mvs {
		if m.Config != nil && !m.Config.Template && vmID(m.Config) == vm.ID {
			return &mvs[i], nil
		}
	}
	return nil, fmt.Errorf("VM %s gibt es auf dem Host nicht mehr", vm.Name)
}

func vmID(c *types.VirtualMachineConfigInfo) string {
	if c.Uuid != "" {
		return c.Uuid // the BIOS UUID the guest sees
	}
	return c.InstanceUuid
}

// guestIsWindows tells Windows guests apart by the guest OS set in VMware
// ("windows2019srv_64Guest", "winNetStandardGuest", …).
func guestIsWindows(guestID string) bool {
	return strings.HasPrefix(strings.ToLower(guestID), "win")
}

// vmFromConfig maps a VMware VM onto the generic VM description. Disks are
// numbered for the restore: IDE stays IDE, every other controller (SCSI,
// SATA, NVMe) becomes a SCSI controller in the order SCSI, SATA, NVMe.
func vmFromConfig(name string, c *types.VirtualMachineConfigInfo, power types.VirtualMachinePowerState) (vm hyperv.VM, skipped []string) {
	vm = hyperv.VM{ID: vmID(c), Name: name, Source: "vmware", OSType: c.GuestId, Generation: 1,
		Version: c.Version, Path: c.Files.VmPathName,
		CPUs: int(c.Hardware.NumCPU), MemoryStartup: int64(c.Hardware.MemoryMB) << 20}
	vm.State = map[types.VirtualMachinePowerState]string{"poweredOn": "Running", "poweredOff": "Off", "suspended": "Saved"}[power]
	if vm.State == "" {
		vm.State = string(power)
	}
	if c.Firmware == string(types.GuestOsDescriptorFirmwareTypeEfi) {
		vm.Generation = 2
		if c.BootOptions != nil && c.BootOptions.EfiSecureBootEnabled != nil && *c.BootOptions.EfiSecureBootEnabled {
			vm.SecureBoot = true
			vm.SecureBootTemplate = "MicrosoftUEFICertificateAuthority"
			if guestIsWindows(c.GuestId) {
				vm.SecureBootTemplate = "MicrosoftWindows"
			}
		}
	}

	ctrls := map[int32]types.BaseVirtualDevice{}
	for _, d := range c.Hardware.Device {
		ctrls[d.GetVirtualDevice().Key] = d
	}
	for _, d := range c.Hardware.Device {
		switch dev := d.(type) {
		case *types.VirtualTPM:
			vm.TPM = true
		case types.BaseVirtualEthernetCard:
			e := dev.GetVirtualEthernetCard()
			nic := hyperv.NIC{Name: deviceLabel(&e.VirtualDevice, fmt.Sprintf("Netzwerkkarte %d", len(vm.NICs)+1)),
				MAC: strings.ToUpper(strings.ReplaceAll(e.MacAddress, ":", "")), StaticMAC: e.AddressType == "manual",
				Model: nicModel(d)}
			switch b := e.Backing.(type) {
			case *types.VirtualEthernetCardNetworkBackingInfo:
				nic.Switch = b.DeviceName
			case *types.VirtualEthernetCardDistributedVirtualPortBackingInfo:
				nic.Switch = b.Port.PortgroupKey
			}
			vm.NICs = append(vm.NICs, nic)
		case *types.VirtualDisk:
			disk, skip := diskOf(dev, ctrls)
			if skip != "" {
				skipped = append(skipped, skip)
				continue
			}
			vm.Disks = append(vm.Disks, disk)
		}
	}
	// controller numbers in the order SCSI, SATA, NVMe (by bus number)
	type ck struct {
		rank, bus int
	}
	var keys []ck
	seen := map[ck]bool{}
	for _, d := range vm.Disks {
		k := ck{ctrlRank(d.Slot), d.ControllerNumber}
		if d.Controller == "SCSI" && !seen[k] {
			seen[k] = true
			keys = append(keys, k)
		}
	}
	sort.Slice(keys, func(i, j int) bool {
		if keys[i].rank != keys[j].rank {
			return keys[i].rank < keys[j].rank
		}
		return keys[i].bus < keys[j].bus
	})
	num := map[ck]int{}
	for i, k := range keys {
		num[k] = i
	}
	for i, d := range vm.Disks {
		if d.Controller == "SCSI" {
			vm.Disks[i].ControllerNumber = num[ck{ctrlRank(d.Slot), d.ControllerNumber}]
		}
	}
	vm.Disks = hyperv.SortDisks(vm.Disks)
	return vm, skipped
}

func deviceLabel(d *types.VirtualDevice, def string) string {
	if d.DeviceInfo != nil {
		if di := d.DeviceInfo.GetDescription(); di != nil && di.Label != "" {
			return di.Label
		}
	}
	return def
}

func nicModel(d types.BaseVirtualDevice) string {
	switch d.(type) {
	case *types.VirtualVmxnet3:
		return "vmxnet3"
	case *types.VirtualE1000e:
		return "e1000e"
	case *types.VirtualE1000:
		return "e1000"
	}
	return strings.ToLower(strings.TrimPrefix(reflect.TypeOf(d).Elem().Name(), "Virtual"))
}

// ctrlRank orders the controller kinds by the slot prefix.
func ctrlRank(slot string) int {
	switch {
	case strings.HasPrefix(slot, "scsi"):
		return 0
	case strings.HasPrefix(slot, "sata"):
		return 1
	case strings.HasPrefix(slot, "nvme"):
		return 2
	}
	return 3
}

// diskOf describes a virtual disk; skip names it when it cannot be backed
// up through a snapshot.
func diskOf(d *types.VirtualDisk, ctrls map[int32]types.BaseVirtualDevice) (disk hyperv.Disk, skip string) {
	label := deviceLabel(&d.VirtualDevice, "Festplatte")
	file := ""
	mode := ""
	switch b := d.Backing.(type) {
	case *types.VirtualDiskFlatVer2BackingInfo:
		file, mode = b.FileName, b.DiskMode
	case *types.VirtualDiskSeSparseBackingInfo:
		file, mode = b.FileName, b.DiskMode
	case *types.VirtualDiskSparseVer2BackingInfo:
		file, mode = b.FileName, b.DiskMode
	case *types.VirtualDiskRawDiskMappingVer1BackingInfo:
		if b.CompatibilityMode == "physicalMode" {
			return disk, label + " (RDM physisch)"
		}
		file, mode = b.FileName, b.DiskMode
	default:
		return disk, label + " (Art nicht unterstützt)"
	}
	if strings.HasPrefix(mode, "independent") {
		return disk, label + " (unabhängig, nicht im Snapshot)"
	}
	unit := 0
	if d.UnitNumber != nil {
		unit = int(*d.UnitNumber)
	}
	disk = hyperv.Disk{Path: file, Size: d.CapacityInBytes, Controller: "SCSI", Location: unit}
	if disk.Size == 0 {
		disk.Size = d.CapacityInKB * 1024
	}
	c := ctrls[d.ControllerKey]
	bus := 0
	if bc, ok := c.(types.BaseVirtualController); ok {
		bus = int(bc.GetVirtualController().BusNumber)
	}
	disk.ControllerNumber = bus
	prefix := "scsi"
	switch c.(type) {
	case *types.VirtualIDEController:
		disk.Controller, prefix = "IDE", "ide"
	case *types.VirtualAHCIController, *types.VirtualSATAController:
		prefix = "sata"
	case *types.VirtualNVMEController:
		prefix = "nvme"
	}
	disk.Slot = fmt.Sprintf("%s%d:%d", prefix, bus, unit)
	if c != nil {
		disk.Options = reflect.TypeOf(c).Elem().Name() // the device key of the export names it
	}
	return disk, ""
}
