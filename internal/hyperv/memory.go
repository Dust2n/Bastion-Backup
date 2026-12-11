package hyperv

import (
	"bytes"
	"context"
	"fmt"
	"sync"
)

// MemoryHost is a Host held in memory, for tests.
type MemoryHost struct {
	mu   sync.Mutex
	vms  []VM
	data map[string][]byte // disk path -> content
	open int               // checkpoints that were not released
	// Fail makes Checkpoint fail for the VM with this name.
	Fail string
}

func NewMemoryHost() *MemoryHost { return &MemoryHost{data: map[string][]byte{}} }

// Add adds a VM; disks maps disk paths to their content.
func (h *MemoryHost) Add(vm VM, disks map[string][]byte) {
	h.mu.Lock()
	defer h.mu.Unlock()
	for path, b := range disks {
		h.data[path] = bytes.Clone(b)
	}
	h.vms = append(h.vms, vm)
}

// Write changes disk content at off, as the running VM would.
func (h *MemoryHost) Write(path string, off int64, b []byte) {
	h.mu.Lock()
	defer h.mu.Unlock()
	copy(h.data[path][off:], b)
}

func (h *MemoryHost) Pending() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.open
}

func (h *MemoryHost) List(ctx context.Context) ([]VM, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	return append([]VM(nil), h.vms...), nil
}

func (h *MemoryHost) Checkpoint(ctx context.Context, vm VM, logf func(string, ...any)) (Checkpoint, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if vm.Name == h.Fail {
		return nil, fmt.Errorf("Checkpoint von %s fehlgeschlagen", vm.Name)
	}
	cp := &memCheckpoint{h: h, data: map[string][]byte{}}
	for _, d := range vm.Disks {
		// like on Hyper-V, the frozen disks of a checkpoint have no size
		// yet: Open reports it
		d.Size = 0
		cp.disks = append(cp.disks, d)
		cp.data[d.Path] = bytes.Clone(h.data[d.Path])
	}
	h.open++
	return cp, nil
}

type memCheckpoint struct {
	h        *MemoryHost
	disks    []Disk
	data     map[string][]byte
	released bool
}

func (c *memCheckpoint) Consistency() string { return "application" }
func (c *memCheckpoint) Disks() []Disk       { return c.disks }

func (c *memCheckpoint) Open(d Disk) (DiskReader, error) {
	b, ok := c.data[d.Path]
	if !ok {
		return nil, fmt.Errorf("%s: nicht gefunden", d.Path)
	}
	return memDisk{bytes.NewReader(b)}, nil
}

func (c *memCheckpoint) Release(ctx context.Context) error {
	c.h.mu.Lock()
	defer c.h.mu.Unlock()
	if !c.released {
		c.released = true
		c.h.open--
	}
	return nil
}

type memDisk struct{ *bytes.Reader }

func (memDisk) Close() error  { return nil }
func (d memDisk) Size() int64 { return d.Reader.Size() }
