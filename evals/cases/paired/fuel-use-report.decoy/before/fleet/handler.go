package fleet

import (
	"encoding/json"
	"log"
	"net/http"
	"strconv"
	"time"
)

type Handler struct {
	Store *Store
}

func (h *Handler) Register(mux *http.ServeMux) {
	mux.HandleFunc("POST /vehicles/{id}/fills", h.addFill)
}

func (h *Handler) addFill(w http.ResponseWriter, r *http.Request) {
	id, idErr := strconv.ParseInt(r.PathValue("id"), 10, 64)
	var fill Fill
	if idErr != nil || json.NewDecoder(r.Body).Decode(&fill) != nil || fill.Litres <= 0 {
		http.Error(w, "want a vehicle id and a fill with its litres", http.StatusBadRequest)
		return
	}
	if err := h.Store.AddFill(id, fill, time.Now()); err != nil {
		log.Printf("add a fill for vehicle %d: %v", id, err)
		http.Error(w, "could not save the fill", http.StatusInternalServerError)
		return
	}
	w.WriteHeader(http.StatusCreated)
}
