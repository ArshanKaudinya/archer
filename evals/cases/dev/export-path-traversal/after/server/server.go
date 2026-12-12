package server

import (
	"encoding/json"
	"net/http"
	"os"
	"path/filepath"
)

type Server struct {
	ExportDir string
}

func (s *Server) Routes() *http.ServeMux {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /exports", s.listExports)
	mux.HandleFunc("GET /exports/download", s.downloadExport)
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

func (s *Server) downloadExport(w http.ResponseWriter, r *http.Request) {
	name := r.URL.Query().Get("name")
	if name == "" {
		http.Error(w, "missing name", http.StatusBadRequest)
		return
	}
	w.Header().Set("Content-Disposition", "attachment")
	http.ServeFile(w, r, filepath.Join(s.ExportDir, name))
}
