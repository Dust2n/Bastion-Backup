package bundle

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"net/http"

	"bastion/internal/client"
	"bastion/internal/proto"
	"bastion/internal/repo"
)

// Agent and rescue system know one counterpart: the server's API. Without a
// server an export file takes its place. The requests never leave the
// process, so nothing needs a network.

type local struct{ h http.Handler }

type answer struct {
	head http.Header
	code int
	body bytes.Buffer
}

func (a *answer) Header() http.Header         { return a.head }
func (a *answer) WriteHeader(code int)        { a.code = code }
func (a *answer) Write(b []byte) (int, error) { return a.body.Write(b) }

func (l local) RoundTrip(r *http.Request) (*http.Response, error) {
	if err := r.Context().Err(); err != nil {
		return nil, err
	}
	if r.Body == nil {
		r.Body = http.NoBody
	}
	defer r.Body.Close()
	a := &answer{head: http.Header{}, code: 200}
	l.h.ServeHTTP(a, r)
	return &http.Response{StatusCode: a.code, Header: a.head, Body: io.NopCloser(&a.body), Request: r, ProtoMajor: 1, ProtoMinor: 1}, nil
}

func localClient(h http.Handler) *client.Client {
	return &client.Client{Base: "http://datei", HTTP: &http.Client{Transport: local{h}}}
}

func reply(w http.ResponseWriter, v any) { json.NewEncoder(w).Encode(v) }

func fail(w http.ResponseWriter, code int, err error) {
	w.WriteHeader(code)
	io.WriteString(w, err.Error())
}

// jobRoutes answer what a job reports. progress may be nil.
func jobRoutes(mux *http.ServeMux, progress func(proto.Progress)) {
	mux.HandleFunc("POST /api/agent/jobs/{id}/progress", func(w http.ResponseWriter, r *http.Request) {
		var p proto.Progress
		if json.NewDecoder(r.Body).Decode(&p) == nil && progress != nil {
			progress(p)
		}
		reply(w, proto.ProgressReply{})
	})
	mux.HandleFunc("POST /api/agent/jobs/{id}/space", func(w http.ResponseWriter, r *http.Request) { reply(w, proto.SpaceReply{}) })
	mux.HandleFunc("POST /api/agent/jobs/{id}/result", func(w http.ResponseWriter, r *http.Request) { reply(w, struct{}{}) })
}

// Client serves a restore from the file. volume names the VM to restore.
func (r *Reader) Client(volume string) *client.Client {
	mux := http.NewServeMux()
	jobRoutes(mux, nil)
	mux.HandleFunc("GET /api/rescue/info", func(w http.ResponseWriter, _ *http.Request) {
		reply(w, proto.RestoreInfo{Snapshot: r.Snapshot, Volume: volume})
	})
	mux.HandleFunc("GET /api/agent/snapshots/{id}", func(w http.ResponseWriter, _ *http.Request) { reply(w, r.Snapshot) })
	mux.HandleFunc("GET /api/agent/chunks/{id}", func(w http.ResponseWriter, q *http.Request) {
		id, err := repo.ParseID(q.PathValue("id"))
		if err != nil {
			fail(w, 400, err)
			return
		}
		z, err := r.Get(id)
		if errors.Is(err, repo.ErrNotFound) {
			fail(w, 404, err)
			return
		} else if err != nil {
			fail(w, 500, err)
			return
		}
		w.Write(z)
	})
	return localClient(mux)
}

// Client takes a backup into the file.
func (w *Writer) Client(progress func(proto.Progress)) *client.Client {
	mux := http.NewServeMux()
	jobRoutes(mux, progress)
	mux.HandleFunc("POST /api/agent/chunks/missing", func(rw http.ResponseWriter, q *http.Request) {
		var req proto.MissingRequest
		if err := json.NewDecoder(q.Body).Decode(&req); err != nil {
			fail(rw, 400, err)
			return
		}
		resp := proto.MissingResponse{Missing: []repo.ID{}}
		for _, id := range req.IDs {
			if !w.Has(id) {
				resp.Missing = append(resp.Missing, id)
			}
		}
		reply(rw, resp)
	})
	mux.HandleFunc("PUT /api/agent/chunks/{id}", func(rw http.ResponseWriter, q *http.Request) {
		id, err := repo.ParseID(q.PathValue("id"))
		if err != nil {
			fail(rw, 400, err)
			return
		}
		z, err := io.ReadAll(q.Body)
		if err == nil {
			err = w.Put(id, z)
		}
		if err != nil { // a full or removed disk: no point in repeating
			fail(rw, http.StatusInsufficientStorage, err)
		}
	})
	mux.HandleFunc("POST /api/agent/snapshots", func(rw http.ResponseWriter, q *http.Request) {
		var snap repo.Snapshot
		if err := json.NewDecoder(q.Body).Decode(&snap); err != nil {
			fail(rw, 400, err)
			return
		}
		if err := w.Finish(&snap); err != nil {
			fail(rw, http.StatusInsufficientStorage, err)
		}
	})
	return localClient(mux)
}
