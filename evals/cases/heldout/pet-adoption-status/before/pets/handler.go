package pets

import (
	"database/sql"
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
)

// Handler serves the shelter staff's pet API.
type Handler struct{ Store *Store }

// GetPet serves GET /pets/{id}.
func (h *Handler) GetPet(w http.ResponseWriter, r *http.Request) {
	id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil {
		http.Error(w, "bad pet id", http.StatusBadRequest)
		return
	}
	pet, err := h.Store.Get(r.Context(), id)
	if errors.Is(err, sql.ErrNoRows) {
		http.Error(w, "no such pet", http.StatusNotFound)
		return
	}
	if err != nil {
		http.Error(w, "could not load the pet", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(pet)
}
