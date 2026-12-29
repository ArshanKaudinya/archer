// Package web serves the build pages.
package web

import (
	"encoding/json"
	"net/http"

	"example.com/builds/logs"
)

// Server answers requests about builds.
type Server struct {
	Hub    *logs.Hub
	Status func(build string) (string, bool)
}

// Routes returns the handler for every page.
func (s *Server) Routes() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /builds/{id}", s.status)
	mux.HandleFunc("GET /builds/{id}/log", s.stream)
	return mux
}

func (s *Server) status(w http.ResponseWriter, r *http.Request) {
	status, ok := s.Status(r.PathValue("id"))
	if !ok {
		http.NotFound(w, r)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(map[string]string{"status": status})
}
