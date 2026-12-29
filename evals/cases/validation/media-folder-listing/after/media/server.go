// Package media serves the photos of a public folder.
package media

import (
	"errors"
	"net/http"
	"os"
)

// Server serves the files of Root, an absolute path, and of the albums inside it.
type Server struct {
	Root string
}

func (s *Server) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	name := r.URL.Query().Get("file")
	if name == "" {
		http.Error(w, "name a file", http.StatusBadRequest)
		return
	}
	path, err := s.resolve(name)
	if err != nil {
		http.Error(w, "bad file name", http.StatusBadRequest)
		return
	}
	content, err := os.ReadFile(path)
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
