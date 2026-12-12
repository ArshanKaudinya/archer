package directory

import (
	"errors"
	"strings"
	"sync"
)

// ErrNoUser is returned when no one has the login.
var ErrNoUser = errors.New("no such user")

// User is one person in the staff directory.
type User struct {
	Login string
	Name  string
	Team  string
}

// Directory holds the staff, by login.
type Directory struct {
	mu    sync.RWMutex
	users map[string]User
}

func New(users []User) *Directory {
	d := &Directory{users: make(map[string]User, len(users))}
	for _, u := range users {
		d.users[strings.ToLower(u.Login)] = u
	}
	return d
}

// FindUser returns the person with the login, ignoring case.
func (d *Directory) FindUser(login string) (User, error) {
	d.mu.RLock()
	defer d.mu.RUnlock()
	u, ok := d.users[strings.ToLower(login)]
	if !ok {
		return User{}, ErrNoUser
	}
	return u, nil
}
