package main

import (
	"log"
	"net/http"
	"time"

	"example.com/pastebin/paste"
)

func main() {
	srv := &http.Server{Addr: ":8080", Handler: paste.Routes(), ReadHeaderTimeout: 5 * time.Second}
	log.Fatal(srv.ListenAndServe())
}
