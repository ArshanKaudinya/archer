package geo

import (
	"encoding/json"
	"net/http"
)

func writePoint(w http.ResponseWriter, p Point) {
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(map[string]float64{"lat": p.Lat, "lon": p.Lon})
}
