package export

import (
	"bufio"
	"os"
)

// WriteGPX writes track to a new GPX file at path.
func WriteGPX(path string, track Track) (err error) {
	f, err := os.Create(path)
	if err != nil {
		return err
	}
	defer func() {
		err = f.Close()
	}()
	w := bufio.NewWriter(f)
	if err := encode(w, track); err != nil {
		return err
	}
	return w.Flush()
}
