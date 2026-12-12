package hooks

import (
	"io"
	"net/http"
)

const maxBody = 1 << 20

// Handler receives push events from the git host.
type Handler struct {
	OnPush func(payload []byte) error
}

func (h *Handler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	body, err := io.ReadAll(io.LimitReader(r.Body, maxBody))
	if err != nil {
		http.Error(w, "cannot read body", http.StatusBadRequest)
		return
	}
	if err := h.OnPush(body); err != nil {
		http.Error(w, "push failed", http.StatusInternalServerError)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
