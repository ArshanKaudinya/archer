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

// SetStatus serves PUT /pets/{id}/status with a body like {"status": "reserved"}.
func (h *Handler) SetStatus(w http.ResponseWriter, r *http.Request) {
	id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
	if err != nil {
		http.Error(w, "bad pet id", http.StatusBadRequest)
		return
	}
	var body struct {
		Status Status `json:"status"`
	}
	if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
		http.Error(w, `the body must be {"status": "..."}`, http.StatusBadRequest)
		return
	}
	if !body.Status.Valid() {
		http.Error(w, "status must be available, reserved or adopted", http.StatusBadRequest)
	}
	err = h.Store.SetStatus(r.Context(), id, body.Status)
	if errors.Is(err, sql.ErrNoRows) {
		http.Error(w, "no such pet", http.StatusNotFound)
		return
	}
	if err != nil {
		http.Error(w, "could not update the pet", http.StatusInternalServerError)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
