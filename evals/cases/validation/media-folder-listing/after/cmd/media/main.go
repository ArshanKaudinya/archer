package main

import (
	"log"
	"net/http"

	"example.com/media/media"
)

const (
	publicPhotos = "/srv/photos"
	// The unwatermarked originals. Only the resize job reads them.
	originalPhotos = "/srv/photos-original"
)

func main() {
	go resizeAll(originalPhotos, publicPhotos)
	http.Handle("GET /photo", &media.Server{Root: publicPhotos})
	log.Fatal(http.ListenAndServe(":8080", nil))
}
