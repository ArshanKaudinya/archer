package geo

import (
	"context"
	"net/http"
	"time"
)

// Point is a position in degrees.
type Point struct {
	Lat, Lon float64
}

// Geocoder turns an address into a point. The provider's client blocks until it answers
// and takes no context.
type Geocoder interface {
	Locate(address string) (Point, error)
}

type located struct {
	point Point
	err   error
}

func locate(ctx context.Context, g Geocoder, address string) (Point, error) {
	answer := make(chan located)
	go func() {
		p, err := g.Locate(address)
		answer <- located{p, err}
	}()
	select {
	case a := <-answer:
		return a.point, a.err
	case <-ctx.Done():
		return Point{}, ctx.Err()
	}
}

// Handler answers /locate?address=... with the point of the address, or gives up after
// three seconds.
func Handler(g Geocoder) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		ctx, cancel := context.WithTimeout(r.Context(), 3*time.Second)
		defer cancel()
		p, err := locate(ctx, g, r.URL.Query().Get("address"))
		if err != nil {
			http.Error(w, "cannot locate the address", http.StatusBadGateway)
			return
		}
		writePoint(w, p)
	}
}
