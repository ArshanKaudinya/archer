// Package web serves the recipe pages.
package web

import (
	"encoding/json"
	"fmt"
	"log"
	"net/http"
	"net/url"
	"strconv"

	"example.com/recipes/recipes"
)

// List answers with the recipes of book as JSON, narrowed by the optional query parameters
// max_minutes and tag.
func List(book *recipes.Book) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		filter, err := parseFilter(r.URL.Query())
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		if err := json.NewEncoder(w).Encode(book.Find(filter)); err != nil {
			log.Printf("recipes: %v", err)
		}
	}
}

func parseFilter(query url.Values) (recipes.Filter, error) {
	filter := recipes.Filter{Tag: query.Get("tag")}
	if text := query.Get("max_minutes"); text != "" {
		minutes, err := strconv.Atoi(text)
		if err != nil || minutes < 1 {
			return recipes.Filter{}, fmt.Errorf("max_minutes must be a whole number from 1")
		}
		filter.MaxMinutes = minutes
	}
	return filter, nil
}
