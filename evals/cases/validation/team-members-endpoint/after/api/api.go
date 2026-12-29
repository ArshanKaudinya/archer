// Package api answers the web client.
package api

import (
	"encoding/json"
	"net/http"

	"example.com/accounts/accounts"
)

// API serves the endpoints of a signed-in user.
type API struct {
	Accounts *accounts.Store
	// UserID returns the id of the user a request is signed in as.
	UserID func(*http.Request) (int64, bool)
}

type profile struct {
	ID    int64  `json:"id"`
	Name  string `json:"name"`
	Email string `json:"email"`
}

// Routes returns the handler for every endpoint.
func (a *API) Routes() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /me", a.me)
	mux.HandleFunc("GET /team/members", a.teamMembers)
	return mux
}

func (a *API) me(w http.ResponseWriter, r *http.Request) {
	user, ok := a.currentUser(r)
	if !ok {
		http.Error(w, "sign in first", http.StatusUnauthorized)
		return
	}
	writeJSON(w, profile{ID: user.ID, Name: user.Name, Email: user.Email})
}

func (a *API) currentUser(r *http.Request) (accounts.User, bool) {
	id, ok := a.UserID(r)
	if !ok {
		return accounts.User{}, false
	}
	return a.Accounts.ByID(id)
}

func writeJSON(w http.ResponseWriter, value any) {
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(value)
}
