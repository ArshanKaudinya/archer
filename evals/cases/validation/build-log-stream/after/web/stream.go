package web

import (
	"fmt"
	"net/http"
	"time"
)

const keepAlive = 20 * time.Second

// stream sends the lines a build prints as server-sent events until the browser leaves.
func (s *Server) stream(w http.ResponseWriter, r *http.Request) {
	build := r.PathValue("id")
	if _, ok := s.Status(build); !ok {
		http.NotFound(w, r)
		return
	}
	flusher, ok := w.(http.Flusher)
	if !ok {
		http.Error(w, "streaming is not supported", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	flusher.Flush()

	lines := s.Hub.Subscribe(build)
	ticker := time.NewTicker(keepAlive)
	defer ticker.Stop()
	for {
		select {
		case <-r.Context().Done():
			return
		case line := <-lines:
			fmt.Fprintf(w, "data: %s\n\n", line)
		case <-ticker.C:
			fmt.Fprint(w, ": keep-alive\n\n")
		}
		flusher.Flush()
	}
}
