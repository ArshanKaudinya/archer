package api

import (
	"net/http"

	"example.com/staff/directory"
)

// SameTeamHandler answers /same-team?a=...&b=... with yes or no.
func SameTeamHandler(d *directory.Directory) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var users [2]directory.UsrRecord
		for i, login := range []string{r.URL.Query().Get("a"), r.URL.Query().Get("b")} {
			u, err := d.GetUsr(login)
			if err != nil {
				http.Error(w, err.Error(), http.StatusNotFound)
				return
			}
			users[i] = u
		}
		if users[0].Team == users[1].Team {
			w.Write([]byte("yes\n"))
		} else {
			w.Write([]byte("no\n"))
		}
	}
}
