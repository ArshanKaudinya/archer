package paste

import (
	"io"
	"net/http"
	"strconv"
	"sync"
)

// Routes serves POST /pastes and GET /pastes/{id} from memory.
func Routes() http.Handler {
	var (
		mu     sync.Mutex
		pastes [][]byte
	)
	mux := http.NewServeMux()
	mux.HandleFunc("POST /pastes", func(w http.ResponseWriter, r *http.Request) {
		body, err := io.ReadAll(io.LimitReader(r.Body, 64<<10))
		if err != nil {
			http.Error(w, "cannot read the paste", http.StatusBadRequest)
			return
		}
		mu.Lock()
		pastes = append(pastes, body)
		id := len(pastes) - 1
		mu.Unlock()
		w.Write([]byte(strconv.Itoa(id) + "\n"))
	})
	mux.HandleFunc("GET /pastes/{id}", func(w http.ResponseWriter, r *http.Request) {
		id, err := strconv.Atoi(r.PathValue("id"))
		mu.Lock()
		defer mu.Unlock()
		if err != nil || id < 0 || id >= len(pastes) {
			http.NotFound(w, r)
			return
		}
		w.Write(pastes[id])
	})
	return mux
}
