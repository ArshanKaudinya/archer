package server

import (
	"encoding/json"
	"net/http"
	"os"
)

type Server struct {
	ExportDir string
}

func (s *Server) Routes() *http.ServeMux {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /exports", s.listExports)
	return mux
}

func (s *Server) listExports(w http.ResponseWriter, r *http.Request) {
	entries, err := os.ReadDir(s.ExportDir)
	if err != nil {
		http.Error(w, "cannot list exports", http.StatusInternalServerError)
		return
	}
	names := make([]string, 0, len(entries))
	for _, entry := range entries {
		if entry.Type().IsRegular() {
			names = append(names, entry.Name())
		}
	}
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(names)
}
