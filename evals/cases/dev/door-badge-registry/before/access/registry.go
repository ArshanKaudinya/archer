// Package access decides which badge opens which door.
package access

import "sync"

type badge struct {
	doors map[string]bool
}

type Registry struct {
	mu     sync.RWMutex
	badges map[string]*badge
}

func NewRegistry() *Registry {
	return &Registry{badges: map[string]*badge{}}
}

// Grant lets the badge open door, adding the badge if it is new.
func (r *Registry) Grant(id, door string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	b, ok := r.badges[id]
	if !ok {
		b = &badge{doors: map[string]bool{}}
		r.badges[id] = b
	}
	b.doors[door] = true
}

func (r *Registry) Allowed(id, door string) bool {
	r.mu.RLock()
	defer r.mu.RUnlock()
	b, ok := r.badges[id]
	return ok && b.doors[door]
}
