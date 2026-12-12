package store

import (
	"fmt"
	"os"
	"path/filepath"
)

type ChunkStore struct {
	Dir string
}

func (s *ChunkStore) path(uploadID string, index int) string {
	return filepath.Join(s.Dir, uploadID, fmt.Sprintf("%06d.part", index))
}

// Remove deletes every chunk of an upload.
func (s *ChunkStore) Remove(uploadID string) error {
	return os.RemoveAll(filepath.Join(s.Dir, uploadID))
}
