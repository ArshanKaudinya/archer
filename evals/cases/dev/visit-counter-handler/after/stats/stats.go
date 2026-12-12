package stats

import (
	"encoding/json"
	"net/http"
	"sync"
)

type Counter struct {
	mu       sync.Mutex
	visits   map[string]int
	visitors map[string]struct{}
}

func NewCounter() *Counter {
	return &Counter{visits: make(map[string]int), visitors: make(map[string]struct{})}
}

func (c *Counter) Track(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		c.mu.Lock()
		c.visits[r.URL.Path]++
		c.mu.Unlock()
		if cookie, err := r.Cookie("visitor"); err == nil {
			c.visitors[cookie.Value] = struct{}{}
		}
		next.ServeHTTP(w, r)
	})
}

func (c *Counter) Report(w http.ResponseWriter, r *http.Request) {
	c.mu.Lock()
	defer c.mu.Unlock()
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(map[string]any{
		"visits":          c.visits,
		"unique_visitors": len(c.visitors),
	})
}
