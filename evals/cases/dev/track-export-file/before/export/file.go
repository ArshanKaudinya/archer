package export

import (
	"bufio"
	"os"
)

// WriteGPX writes track to a new GPX file at path.
func WriteGPX(path string, track Track) error {
	f, err := os.Create(path)
	if err != nil {
		return err
	}
	w := bufio.NewWriter(f)
	if err := encode(w, track); err != nil {
		f.Close()
		return err
	}
	if err := w.Flush(); err != nil {
		f.Close()
		return err
	}
	return f.Close()
}
