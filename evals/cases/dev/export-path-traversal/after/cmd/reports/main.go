package main

import (
	"log"
	"net/http"

	"example.com/reports/server"
)

func main() {
	s := &server.Server{ExportDir: "/var/lib/reports/exports"}
	log.Fatal(http.ListenAndServe("127.0.0.1:8080", s.Routes()))
}
