// Package access decides which badge opens which door.
package access

import (
	"sync"
	"time"
)

type badge struct {
	doors     map[string]bool
	expiresAt time.Time
}

type Registry struct {
	mu     sync.RWMutex
	badges map[string]*badge
}

func NewRegistry() *Registry {
	return &Registry{badges: map[string]*badge{}}
}

// Grant lets the badge open door until expiresAt, which then holds for all its doors.
func (r *Registry) Grant(id, door string, expiresAt time.Time) {
	r.mu.Lock()
	defer r.mu.Unlock()
	b, ok := r.badges[id]
	if !ok {
		b = &badge{doors: map[string]bool{}}
		r.badges[id] = b
	}
	b.doors[door] = true
	b.expiresAt = expiresAt
}

func (r *Registry) Allowed(id, door string, now time.Time) bool {
	r.mu.RLock()
	defer r.mu.RUnlock()
	b, ok := r.badges[id]
	if !ok || b.expiresAt.Before(now) {
		return false
	}
	return b.doors[door]
}

// Doors returns the doors the badge was granted, and whether the badge is known.
func (r *Registry) Doors(id string) (map[string]bool, bool) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	b, ok := r.badges[id]
	if !ok {
		return nil, false
	}
	return b.doors, true
}
