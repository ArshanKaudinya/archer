package store

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
)

type ChunkStore struct {
	Dir string
}

func (s *ChunkStore) path(uploadID string, index int) string {
	return filepath.Join(s.Dir, uploadID, fmt.Sprintf("%06d.part", index))
}

// Save stores one chunk of an upload, replacing any earlier copy of it.
func (s *ChunkStore) Save(uploadID string, index int, r io.Reader) error {
	if err := os.MkdirAll(filepath.Join(s.Dir, uploadID), 0o750); err != nil {
		return err
	}
	file, err := os.Create(s.path(uploadID, index))
	if err != nil {
		return err
	}
	if _, err := io.Copy(file, r); err != nil {
		return fmt.Errorf("write chunk %d of %s: %w", index, uploadID, err)
	}
	return file.Close()
}

// Remove deletes every chunk of an upload.
func (s *ChunkStore) Remove(uploadID string) error {
	return os.RemoveAll(filepath.Join(s.Dir, uploadID))
}
