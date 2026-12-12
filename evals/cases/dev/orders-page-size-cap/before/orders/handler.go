package orders

import (
	"encoding/json"
	"net/http"
)

// Handler serves the orders API.
type Handler struct {
	store Store
}

// NewHandler serves the orders in store.
func NewHandler(store Store) *Handler {
	return &Handler{store: store}
}

// List writes every order as JSON, newest first.
func (h *Handler) List(w http.ResponseWriter, r *http.Request) {
	orders, err := h.store.All(r.Context())
	if err != nil {
		http.Error(w, "could not read the orders", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(orders)
}
