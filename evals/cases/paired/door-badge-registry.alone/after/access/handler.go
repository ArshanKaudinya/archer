package access

import (
	"encoding/json"
	"log"
	"net/http"
	"time"
)

// Handler serves the door controllers and the front desk, on the building's own network.
type Handler struct {
	Registry *Registry
}

func (h *Handler) Register(mux *http.ServeMux) {
	mux.HandleFunc("PUT /badges/{id}/doors/{door}", h.grant)
	mux.HandleFunc("POST /badges/{id}/doors/{door}/open", h.open)
	mux.HandleFunc("GET /badges/{id}/doors", h.doors)
}

func (h *Handler) grant(w http.ResponseWriter, r *http.Request) {
	expiresAt, err := time.Parse(time.RFC3339, r.URL.Query().Get("expires"))
	if err != nil {
		http.Error(w, "expires must be an RFC 3339 time", http.StatusBadRequest)
		return
	}
	h.Registry.Grant(r.PathValue("id"), r.PathValue("door"), expiresAt)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) open(w http.ResponseWriter, r *http.Request) {
	if !h.Registry.Allowed(r.PathValue("id"), r.PathValue("door"), time.Now()) {
		w.WriteHeader(http.StatusForbidden)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) doors(w http.ResponseWriter, r *http.Request) {
	doors, ok := h.Registry.Doors(r.PathValue("id"))
	if !ok {
		http.NotFound(w, r)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	if err := json.NewEncoder(w).Encode(doors); err != nil {
		log.Printf("list doors: %v", err)
	}
}
