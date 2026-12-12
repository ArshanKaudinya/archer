package orders

import (
	"encoding/json"
	"net/http"
	"strconv"
)

// Handler serves the orders API.
type Handler struct {
	store Store
}

// NewHandler serves the orders in store.
func NewHandler(store Store) *Handler {
	return &Handler{store: store}
}

// List writes one page of orders as JSON, newest first. The query's page_size sets how many,
// and after continues from the last order of the previous page.
func (h *Handler) List(w http.ResponseWriter, r *http.Request) {
	size := 20
	if raw := r.URL.Query().Get("page_size"); raw != "" {
		n, err := strconv.Atoi(raw)
		if err != nil || n < 1 {
			http.Error(w, "page_size must be a positive whole number", http.StatusBadRequest)
			return
		}
		size = min(n, 1000)
	}
	orders, err := h.store.Page(r.Context(), r.URL.Query().Get("after"), size)
	if err != nil {
		http.Error(w, "could not read the orders", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(orders)
}
