package tiles

import (
	"errors"
	"fmt"
	"log"
	"net/http"
	"strconv"
)

type Handler struct {
	Upstream *Upstream
	Cache    *Cache
}

// ServeHTTP answers GET /tiles/{z}/{x}/{y}.
func (h *Handler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	z, zErr := strconv.Atoi(r.PathValue("z"))
	x, xErr := strconv.Atoi(r.PathValue("x"))
	y, yErr := strconv.Atoi(r.PathValue("y"))
	if zErr != nil || xErr != nil || yErr != nil {
		http.Error(w, "tile coordinates must be numbers", http.StatusBadRequest)
		return
	}
	key := fmt.Sprintf("%d%d%d", z, x, y)
	image, ok := h.Cache.Get(key)
	if !ok {
		var err error
		image, err = h.Upstream.Fetch(z, x, y)
		if errors.Is(err, ErrNoTile) {
			http.NotFound(w, r)
			return
		}
		if err != nil {
			log.Printf("tile %d/%d/%d: %v", z, x, y, err)
			http.Error(w, "the map server is unavailable", http.StatusBadGateway)
			return
		}
		h.Cache.Put(key, image)
	}
	w.Header().Set("Content-Type", "image/png")
	w.Write(image)
}
