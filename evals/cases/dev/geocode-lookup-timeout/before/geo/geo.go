package geo

import "net/http"

// Point is a position in degrees.
type Point struct {
	Lat, Lon float64
}

// Geocoder turns an address into a point. The provider's client blocks until it answers
// and takes no context.
type Geocoder interface {
	Locate(address string) (Point, error)
}

// Handler answers /locate?address=... with the point of the address.
func Handler(g Geocoder) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		p, err := g.Locate(r.URL.Query().Get("address"))
		if err != nil {
			http.Error(w, "cannot locate the address", http.StatusBadGateway)
			return
		}
		writePoint(w, p)
	}
}
