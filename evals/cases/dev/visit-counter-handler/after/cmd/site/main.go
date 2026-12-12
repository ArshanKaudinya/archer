package main

import (
	"log"
	"net/http"

	"example.com/site/stats"
)

func main() {
	counter := stats.NewCounter()
	mux := http.NewServeMux()
	mux.Handle("/", http.FileServer(http.Dir("public")))
	mux.HandleFunc("GET /stats", counter.Report)
	log.Fatal(http.ListenAndServe("127.0.0.1:8080", counter.Track(mux)))
}
