package api

import "net/http"

// teamMembers lists the people in the signed-in user's team, for the assignee picker.
func (a *API) teamMembers(w http.ResponseWriter, r *http.Request) {
	user, ok := a.currentUser(r)
	if !ok {
		http.Error(w, "sign in first", http.StatusUnauthorized)
		return
	}
	writeJSON(w, a.Accounts.InTeam(user.Team))
}
