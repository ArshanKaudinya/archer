package media

import (
	"errors"
	"path/filepath"
	"strings"
)

var errOutside = errors.New("the path leaves the served folder")

// resolve returns the full path of name, which may be in an album, such as "2024/lake.jpg".
func (s *Server) resolve(name string) (string, error) {
	full := filepath.Join(s.Root, filepath.FromSlash(name))
	if !strings.HasPrefix(full, s.Root) {
		return "", errOutside
	}
	return full, nil
}
