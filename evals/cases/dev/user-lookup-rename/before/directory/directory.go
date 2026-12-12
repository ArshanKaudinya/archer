package directory

import (
	"errors"
	"strings"
	"sync"
)

// ErrNoUsr is returned when no one has the login.
var ErrNoUsr = errors.New("no such user")

// UsrRecord is one person in the staff directory.
type UsrRecord struct {
	Login string
	Name  string
	Team  string
}

// Directory holds the staff, by login.
type Directory struct {
	mu    sync.RWMutex
	users map[string]UsrRecord
}

func New(users []UsrRecord) *Directory {
	d := &Directory{users: make(map[string]UsrRecord, len(users))}
	for _, u := range users {
		d.users[strings.ToLower(u.Login)] = u
	}
	return d
}

// GetUsr returns the person with the login, ignoring case.
func (d *Directory) GetUsr(login string) (UsrRecord, error) {
	d.mu.RLock()
	defer d.mu.RUnlock()
	u, ok := d.users[strings.ToLower(login)]
	if !ok {
		return UsrRecord{}, ErrNoUsr
	}
	return u, nil
}
