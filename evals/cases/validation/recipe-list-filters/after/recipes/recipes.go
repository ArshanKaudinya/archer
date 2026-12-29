// Package recipes keeps the recipe collection.
package recipes

import (
	"slices"
	"strings"
)

// Recipe is one dish.
type Recipe struct {
	Title   string   `json:"title"`
	Minutes int      `json:"minutes"`
	Tags    []string `json:"tags"`
}

// Filter narrows a list of recipes. Its zero value keeps every recipe.
type Filter struct {
	// MaxMinutes is the longest a recipe may take, or 0 for any time.
	MaxMinutes int
	// Tag is a tag a recipe must have, in any case, or "" for any recipe.
	Tag string
}

func (f Filter) keeps(recipe Recipe) bool {
	if f.MaxMinutes > 0 && recipe.Minutes > f.MaxMinutes {
		return false
	}
	return f.Tag == "" || slices.ContainsFunc(recipe.Tags, func(tag string) bool {
		return strings.EqualFold(tag, f.Tag)
	})
}

// Book is a fixed list of recipes, safe to read from several goroutines.
type Book struct {
	recipes []Recipe
}

func NewBook(recipes ...Recipe) *Book {
	return &Book{recipes: recipes}
}

// Find returns the recipes filter keeps, in the order they were added.
func (b *Book) Find(filter Filter) []Recipe {
	found := []Recipe{}
	for _, recipe := range b.recipes {
		if filter.keeps(recipe) {
			found = append(found, recipe)
		}
	}
	return found
}
