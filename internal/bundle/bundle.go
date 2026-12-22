// Package bundle is the export file (*.bastion): one backup with all its
// data in a single encrypted file. It carries a backup where no connection
// to the server exists: to a machine that is restored without a server, from
// a machine that is backed up without one, to another server or onto tape.
//
//	header   magic, scrypt salt, sealed file key
//	info     Info as JSON, so a reader knows early what the file holds
//	chunks   length, chunk ID, compressed data; a length of 0 ends the list
//	snapshot the backup's description as JSON
//	index    chunk ID, offset and length of every chunk
//	trailer  offsets of snapshot and index, end mark
//
// The file is written and imported as a stream; a restore reads single
// chunks through the index. Everything but the header is sealed with
// AES-256-GCM under a random key of its own, each part bound to its role.
package bundle

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"sync"
	"time"

	"golang.org/x/crypto/scrypt"

	"bastion/internal/proto"
	"bastion/internal/repo"
)

// Ext is the file name extension of an export file.
const Ext = ".bastion"

// MinPassphrase is the shortest accepted password. Whoever finds the file
// can try passwords at leisure.
const MinPassphrase = 12

const (
	magic     = "BASTION-EXPORT-1"
	endMark   = "BASTION-EXPORT-E"
	nonceSize = 12
	overhead  = nonceSize + 16
	headSize  = len(magic) + 16 + 32 + overhead
	tailSize  = 16 + len(endMark)
	maxChunk  = 17 << 20
	maxPart   = 4 << 30 // snapshot or index
	idxEntry  = 32 + 8 + 4
)

var (
	ErrNoBundle   = errors.New("keine Bastion-Exportdatei")
	ErrPassphrase = errors.New("Passwort falsch")
	ErrIncomplete = errors.New("Exportdatei ist unvollständig (Kopieren abgebrochen?)")
)

// cost of a password guess; tests lower it.
var cost = 1 << 16

// Info says what an export file holds.
type Info struct {
	SnapshotID string    `json:"snapshot_id"`
	AgentID    string    `json:"agent_id,omitempty"`
	Hostname   string    `json:"hostname"`
	OS         string    `json:"os"`
	Kind       string    `json:"kind"`
	Time       time.Time `json:"time"`
	Volume     string    `json:"volume,omitempty"` // the one VM taken from a host backup
	Bytes      int64     `json:"bytes,omitempty"`  // 0: not known when the file was begun
	// Zones lets the rescue system show times as the machine showed them.
	Zones []proto.ZoneOffset `json:"zones,omitempty"`
}

// InfoOf describes a snapshot.
func InfoOf(s *repo.Snapshot) Info {
	in := Info{SnapshotID: s.ID, AgentID: s.AgentID, Hostname: s.Hostname, OS: s.OS, Kind: s.Kind, Time: s.Time}
	for _, v := range s.Volumes {
		in.Bytes += v.Bytes
	}
	return in
}

// Name is the name of what is in the file: the machine or the VM.
func (i Info) Name() string {
	if i.Volume != "" {
		return i.Volume
	}
	return i.Hostname
}

// FileName suggests a name for the file.
func (i Info) FileName() string {
	name := strings.Map(func(r rune) rune {
		if r < ' ' || strings.ContainsRune(`<>:"/\|?*`, r) {
			return '_'
		}
		return r
	}, i.Name())
	return name + "_" + i.Time.Local().Format("2006-01-02_1504") + Ext
}

func passKey(pass string, salt []byte) (cipher.AEAD, error) {
	k, err := scrypt.Key([]byte(pass), salt, cost, 8, 1, 32)
	if err != nil {
		return nil, err
	}
	return aead(k)
}

func aead(key []byte) (cipher.AEAD, error) {
	b, err := aes.NewCipher(key)
	if err != nil {
		return nil, err
	}
	return cipher.NewGCM(b)
}

func open(a cipher.AEAD, b []byte, role string) ([]byte, error) {
	if len(b) < overhead {
		return nil, errors.New("Exportdatei beschädigt")
	}
	out, err := a.Open(nil, b[:nonceSize], b[nonceSize:], []byte(role))
	if err != nil {
		return nil, errors.New("Exportdatei beschädigt")
	}
	return out, nil
}

func chunkRole(id repo.ID) string { return "chunk" + string(id[:]) }

// ---------- writing ----------

// Writer writes an export file. Put may be called from several goroutines.
type Writer struct {
	mu    sync.Mutex
	w     io.Writer
	a     cipher.AEAD
	off   int64
	nonce uint64
	index map[repo.ID]struct{}
	order []byte
	err   error
}

// NewWriter begins an export file on w.
func NewWriter(w io.Writer, pass string, info Info) (*Writer, error) {
	if len([]rune(pass)) < MinPassphrase {
		return nil, fmt.Errorf("das Passwort braucht mindestens %d Zeichen", MinPassphrase)
	}
	salt, key := make([]byte, 16), make([]byte, 32)
	if _, err := rand.Read(salt); err != nil {
		return nil, err
	}
	if _, err := rand.Read(key); err != nil {
		return nil, err
	}
	pk, err := passKey(pass, salt)
	if err != nil {
		return nil, err
	}
	a, err := aead(key)
	if err != nil {
		return nil, err
	}
	n := make([]byte, nonceSize)
	if _, err := rand.Read(n); err != nil {
		return nil, err
	}
	head := append([]byte(magic), salt...)
	head = append(head, pk.Seal(n, n, key, []byte("key"))...)
	bw := &Writer{w: w, a: a, index: map[repo.ID]struct{}{}}
	if err := bw.write(head); err != nil {
		return nil, err
	}
	info.Zones = proto.ZoneOffsets(time.Now())
	b, _ := json.Marshal(info)
	return bw, bw.part(b, "info")
}

func (w *Writer) write(b []byte) error {
	if w.err != nil {
		return w.err
	}
	n, err := w.w.Write(b)
	w.off += int64(n)
	if err != nil && w.off > 4<<30-64<<20 && w.off <= 4<<30 {
		err = fmt.Errorf("%w. Der Datenträger ist vermutlich mit FAT32 formatiert, das keine Dateien über 4 GB erlaubt. Bitte NTFS oder exFAT verwenden", err)
	}
	w.err = err
	return err
}

// seal encrypts under a counter: the key is used for this file only.
func (w *Writer) seal(n uint64, b []byte, role string) []byte {
	nonce := make([]byte, nonceSize, len(b)+overhead)
	binary.BigEndian.PutUint64(nonce[4:], n)
	return w.a.Seal(nonce, nonce, b, []byte(role))
}

func (w *Writer) part(b []byte, role string) error {
	w.nonce++
	s := w.seal(w.nonce, b, role)
	if err := w.write(binary.BigEndian.AppendUint64(nil, uint64(len(s)))); err != nil {
		return err
	}
	return w.write(s)
}

// Has reports whether the chunk is in the file already.
func (w *Writer) Has(id repo.ID) bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	_, ok := w.index[id]
	return ok
}

// Put adds a compressed chunk; one already in the file is skipped.
func (w *Writer) Put(id repo.ID, z []byte) error {
	if len(z)+overhead > maxChunk {
		return fmt.Errorf("Datenblock %s ist zu groß", id)
	}
	w.mu.Lock()
	if _, ok := w.index[id]; ok || w.err != nil {
		defer w.mu.Unlock()
		return w.err
	}
	w.index[id] = struct{}{}
	w.nonce++
	n := w.nonce
	w.mu.Unlock()

	s := w.seal(n, z, chunkRole(id))
	rec := binary.BigEndian.AppendUint32(make([]byte, 0, 36), uint32(len(s)))
	rec = append(rec, id[:]...)

	w.mu.Lock()
	defer w.mu.Unlock()
	if err := w.write(rec); err != nil {
		return err
	}
	w.order = append(w.order, id[:]...)
	w.order = binary.BigEndian.AppendUint64(w.order, uint64(w.off))
	w.order = binary.BigEndian.AppendUint32(w.order, uint32(len(s)))
	return w.write(s)
}

// Finish completes the file. Without it no reader accepts the file.
func (w *Writer) Finish(s *repo.Snapshot) error {
	w.mu.Lock()
	defer w.mu.Unlock()
	b, err := json.Marshal(s)
	if err != nil {
		return err
	}
	if err := w.write(make([]byte, 4)); err != nil {
		return err
	}
	tail := binary.BigEndian.AppendUint64(nil, uint64(w.off))
	if err := w.part(b, "snapshot"); err != nil {
		return err
	}
	tail = binary.BigEndian.AppendUint64(tail, uint64(w.off))
	if err := w.part(w.order, "index"); err != nil {
		return err
	}
	return w.write(append(tail, endMark...))
}

// Size returns the bytes written so far.
func (w *Writer) Size() int64 {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.off
}

// ---------- reading ----------

// Is reports whether r begins like an export file.
func Is(r io.Reader) bool {
	b := make([]byte, len(magic))
	_, err := io.ReadFull(r, b)
	return err == nil && string(b) == magic
}

// begin reads header and info.
func begin(r io.Reader, pass string) (cipher.AEAD, Info, error) {
	var info Info
	head := make([]byte, headSize)
	if _, err := io.ReadFull(r, head); err != nil || string(head[:len(magic)]) != magic {
		return nil, info, ErrNoBundle
	}
	pk, err := passKey(pass, head[len(magic):len(magic)+16])
	if err != nil {
		return nil, info, err
	}
	key, err := open(pk, head[len(magic)+16:], "key")
	if err != nil {
		return nil, info, ErrPassphrase
	}
	a, err := aead(key)
	if err != nil {
		return nil, info, err
	}
	b, err := readPart(r, a, "info", 1<<20)
	if err != nil {
		return nil, info, err
	}
	return a, info, json.Unmarshal(b, &info)
}

func incomplete(err error) error {
	if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) {
		return ErrIncomplete
	}
	return err
}

func readPart(r io.Reader, a cipher.AEAD, role string, limit uint64) ([]byte, error) {
	var n [8]byte
	if _, err := io.ReadFull(r, n[:]); err != nil {
		return nil, incomplete(err)
	}
	size := binary.BigEndian.Uint64(n[:])
	if size > limit {
		return nil, errors.New("Exportdatei beschädigt")
	}
	// grows with what is really there, not with what the length claims
	var b bytes.Buffer
	if _, err := io.CopyN(&b, r, int64(size)); err != nil {
		return nil, incomplete(err)
	}
	return open(a, b.Bytes(), role)
}

// Scanner reads an export file from start to end, e.g. from an upload.
type Scanner struct {
	Info Info
	r    io.Reader
	a    cipher.AEAD
}

func NewScanner(r io.Reader, pass string) (*Scanner, error) {
	a, info, err := begin(r, pass)
	if err != nil {
		return nil, err
	}
	return &Scanner{Info: info, r: r, a: a}, nil
}

// Chunks calls fn with every compressed chunk and returns the snapshot.
func (s *Scanner) Chunks(fn func(id repo.ID, z []byte) error) (*repo.Snapshot, error) {
	var buf []byte
	for {
		var n [4]byte
		if _, err := io.ReadFull(s.r, n[:]); err != nil {
			return nil, incomplete(err)
		}
		size := binary.BigEndian.Uint32(n[:])
		if size == 0 {
			break
		}
		if size > maxChunk {
			return nil, errors.New("Exportdatei beschädigt")
		}
		var id repo.ID
		if _, err := io.ReadFull(s.r, id[:]); err != nil {
			return nil, incomplete(err)
		}
		if cap(buf) < int(size) {
			buf = make([]byte, size)
		}
		buf = buf[:size]
		if _, err := io.ReadFull(s.r, buf); err != nil {
			return nil, incomplete(err)
		}
		z, err := open(s.a, buf, chunkRole(id))
		if err != nil {
			return nil, err
		}
		if err := fn(id, z); err != nil {
			return nil, err
		}
	}
	b, err := readPart(s.r, s.a, "snapshot", maxPart)
	if err != nil {
		return nil, err
	}
	var snap repo.Snapshot
	if err := json.Unmarshal(b, &snap); err != nil {
		return nil, err
	}
	// the rest must be there too: a file cut off here can not be restored
	// without a server
	if _, err := readPart(s.r, s.a, "index", maxPart); err != nil {
		return nil, err
	}
	tail := make([]byte, tailSize)
	if _, err := io.ReadFull(s.r, tail); err != nil || string(tail[16:]) != endMark {
		return nil, ErrIncomplete
	}
	return &snap, nil
}

type place struct {
	off int64
	n   uint32
}

// Reader gives access to single chunks of a complete file.
type Reader struct {
	Info     Info
	Snapshot *repo.Snapshot
	f        *os.File
	a        cipher.AEAD
	index    map[repo.ID]place
}

func Open(path, pass string) (*Reader, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	r, err := newReader(f, pass)
	if err != nil {
		f.Close()
		return nil, err
	}
	return r, nil
}

func newReader(f *os.File, pass string) (*Reader, error) {
	a, info, err := begin(f, pass)
	if err != nil {
		return nil, err
	}
	st, err := f.Stat()
	if err != nil {
		return nil, err
	}
	tail := make([]byte, tailSize)
	if _, err := f.ReadAt(tail, st.Size()-int64(tailSize)); err != nil || string(tail[16:]) != endMark {
		return nil, ErrIncomplete
	}
	part := func(off uint64, role string) ([]byte, error) {
		return readPart(io.NewSectionReader(f, int64(off), st.Size()), a, role, maxPart)
	}
	b, err := part(binary.BigEndian.Uint64(tail), "snapshot")
	if err != nil {
		return nil, err
	}
	r := &Reader{Info: info, f: f, a: a, index: map[repo.ID]place{}}
	if err := json.Unmarshal(b, &r.Snapshot); err != nil {
		return nil, err
	}
	if b, err = part(binary.BigEndian.Uint64(tail[8:]), "index"); err != nil {
		return nil, err
	}
	for ; len(b) >= idxEntry; b = b[idxEntry:] {
		r.index[repo.ID(b[:32])] = place{off: int64(binary.BigEndian.Uint64(b[32:])), n: binary.BigEndian.Uint32(b[40:])}
	}
	return r, nil
}

// Get returns a chunk in compressed form.
func (r *Reader) Get(id repo.ID) ([]byte, error) {
	p, ok := r.index[id]
	if !ok || p.n > maxChunk {
		return nil, repo.ErrNotFound
	}
	b := make([]byte, p.n)
	if _, err := r.f.ReadAt(b, p.off); err != nil {
		return nil, incomplete(err)
	}
	return open(r.a, b, chunkRole(id))
}

// Verify reads everything once and compares the checksums.
func (r *Reader) Verify(progress func(done, total int)) error {
	get := func(id repo.ID) ([]byte, error) {
		z, err := r.Get(id)
		if err != nil {
			return nil, err
		}
		b, err := repo.Decompress(z)
		if err == nil && repo.Hash(b) != id {
			err = fmt.Errorf("Datenblock %s: Prüfsumme falsch", id)
		}
		return b, err
	}
	need := map[repo.ID]struct{}{}
	if err := r.Snapshot.Refs(get, func(id repo.ID) { need[id] = struct{}{} }); err != nil {
		return err
	}
	done := 0
	for id := range need {
		if _, err := get(id); err != nil {
			return err
		}
		if done++; progress != nil {
			progress(done, len(need))
		}
	}
	return nil
}

func (r *Reader) Close() error { return r.f.Close() }
