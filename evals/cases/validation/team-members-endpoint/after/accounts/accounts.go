// Package accounts keeps the people who can sign in.
package accounts

import (
	"cmp"
	"slices"
	"sync"
)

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

// InTeam returns the users of team, by name.
func (s *Store) InTeam(team string) []User {
	s.mu.RLock()
	defer s.mu.RUnlock()
	members := []User{}
	for _, user := range s.users {
		if user.Team == team {
			members = append(members, user)
		}
	}
	slices.SortFunc(members, func(a, b User) int {
		return cmp.Or(cmp.Compare(a.Name, b.Name), cmp.Compare(a.ID, b.ID))
	})
	return members
}
