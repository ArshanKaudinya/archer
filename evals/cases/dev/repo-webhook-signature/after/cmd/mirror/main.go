package main

import (
	"log"
	"net/http"
	"os"
	"os/exec"

	"example.com/mirror/hooks"
)

func main() {
	secret := os.Getenv("WEBHOOK_SECRET")
	if secret == "" {
		log.Fatal("set WEBHOOK_SECRET to the secret configured on the git host")
	}
	handler := &hooks.Handler{Secret: []byte(secret), OnPush: func([]byte) error {
		return exec.Command("git", "-C", "/srv/mirror", "fetch", "--prune").Run()
	}}
	log.Fatal(http.ListenAndServe(":8080", handler))
}
