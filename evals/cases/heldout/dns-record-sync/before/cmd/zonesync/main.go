package main

import (
	"context"
	"log"
	"net/http"
	"os"
	"time"

	"example.com/zonesync/zonesync"
)

func main() {
	client := &zonesync.Client{
		BaseURL: "https://api.dns.example",
		Token:   os.Getenv("ZONESYNC_TOKEN"),
		HTTP:    &http.Client{Timeout: 15 * time.Second},
	}
	rec := zonesync.Record{Name: "home", Type: "A", Value: os.Args[2], TTL: 300}
	if err := client.Put(context.Background(), os.Args[1], rec); err != nil {
		log.Fatal(err)
	}
}
