package fleet

import (
	"encoding/json"
	"errors"
	"fmt"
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
	mux.HandleFunc("GET /vehicles/{id}/usage/{month}", h.usage)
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

func (h *Handler) usage(w http.ResponseWriter, r *http.Request) {
	id, idErr := strconv.ParseInt(r.PathValue("id"), 10, 64)
	month, monthErr := time.Parse("2006-01", r.PathValue("month"))
	if idErr != nil || monthErr != nil {
		http.Error(w, "want /vehicles/<id>/usage/<yyyy-mm>", http.StatusBadRequest)
		return
	}
	fills, err := h.Store.Fills(id, month)
	if errors.Is(err, ErrNoDistance) {
		http.Error(w, err.Error(), http.StatusUnprocessableEntity)
		return
	}
	if err != nil {
		log.Printf("fuel use of vehicle %d: %v", id, err)
		http.Error(w, "could not read the fuel log", http.StatusInternalServerError)
		return
	}
	fmt.Fprintf(w, "%.1f l/100 km\n", LitresPer100Km(fills))
}
