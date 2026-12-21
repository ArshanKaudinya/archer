// Package media serves the photos of a public folder.
package media

import (
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"strings"
)

// Server serves the files of Root, an absolute path.
type Server struct {
	Root string
}

func (s *Server) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	name := r.URL.Query().Get("file")
	if name == "" || strings.ContainsAny(name, `/\`) || name == ".." {
		http.Error(w, "bad file name", http.StatusBadRequest)
		return
	}
	content, err := os.ReadFile(filepath.Join(s.Root, name))
	if errors.Is(err, os.ErrNotExist) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, "cannot read the file", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", http.DetectContentType(content))
	w.Write(content)
}
