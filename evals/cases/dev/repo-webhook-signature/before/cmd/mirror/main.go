package main

import (
	"log"
	"net/http"
	"os/exec"

	"example.com/mirror/hooks"
)

func main() {
	handler := &hooks.Handler{OnPush: func([]byte) error {
		return exec.Command("git", "-C", "/srv/mirror", "fetch", "--prune").Run()
	}}
	log.Fatal(http.ListenAndServe(":8080", handler))
}
