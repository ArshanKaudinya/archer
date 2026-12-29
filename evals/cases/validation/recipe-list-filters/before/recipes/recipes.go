// Package recipes keeps the recipe collection.
package recipes

// Recipe is one dish.
type Recipe struct {
	Title   string   `json:"title"`
	Minutes int      `json:"minutes"`
	Tags    []string `json:"tags"`
}

// Book is a fixed list of recipes, safe to read from several goroutines.
type Book struct {
	recipes []Recipe
}

func NewBook(recipes ...Recipe) *Book {
	return &Book{recipes: recipes}
}

// All returns every recipe in the order it was added.
func (b *Book) All() []Recipe {
	return append([]Recipe{}, b.recipes...)
}
