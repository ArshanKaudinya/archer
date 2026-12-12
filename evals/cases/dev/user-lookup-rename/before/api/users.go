package api

import (
	"encoding/json"
	"errors"
	"net/http"

	"example.com/staff/directory"
)

// UserHandler answers /users/{login} with the person's name and team.
func UserHandler(d *directory.Directory) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		u, err := d.GetUsr(r.PathValue("login"))
		if errors.Is(err, directory.ErrNoUsr) {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(map[string]string{"name": u.Name, "team": u.Team})
	}
}
