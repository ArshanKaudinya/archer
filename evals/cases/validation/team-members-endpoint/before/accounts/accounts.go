// Package accounts keeps the people who can sign in.
package accounts

import "sync"

// User is someone with an account. Everyone belongs to exactly one team.
type User struct {
	ID           int64
	Team         string
	Name         string
	Email        string
	PasswordHash string
	ResetToken   string
}

// Store holds users in memory.
type Store struct {
	mu    sync.RWMutex
	users map[int64]User
}

func NewStore(users ...User) *Store {
	store := &Store{users: make(map[int64]User)}
	for _, user := range users {
		store.users[user.ID] = user
	}
	return store
}

// ByID returns the user with id.
func (s *Store) ByID(id int64) (User, bool) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	user, ok := s.users[id]
	return user, ok
}
