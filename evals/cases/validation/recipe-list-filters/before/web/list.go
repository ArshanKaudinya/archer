// Package web serves the recipe pages.
package web

import (
	"encoding/json"
	"log"
	"net/http"

	"example.com/recipes/recipes"
)

// List answers with the recipes of book as JSON.
func List(book *recipes.Book) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		if err := json.NewEncoder(w).Encode(book.All()); err != nil {
			log.Printf("recipes: %v", err)
		}
	}
}
