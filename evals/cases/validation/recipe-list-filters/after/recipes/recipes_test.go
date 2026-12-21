package recipes

import (
	"slices"
	"testing"
)

func TestFind(t *testing.T) {
	book := NewBook(
		Recipe{Title: "Dal", Minutes: 45, Tags: []string{"Vegan", "dinner"}},
		Recipe{Title: "Omelette", Minutes: 10, Tags: []string{"breakfast"}},
		Recipe{Title: "Porridge", Minutes: 15, Tags: []string{"vegan", "breakfast"}},
	)
	for name, test := range map[string]struct {
		filter Filter
		want   []string
	}{
		"everything":        {Filter{}, []string{"Dal", "Omelette", "Porridge"}},
		"up to the minutes": {Filter{MaxMinutes: 15}, []string{"Omelette", "Porridge"}},
		"tag in any case":   {Filter{Tag: "vegan"}, []string{"Dal", "Porridge"}},
		"both":              {Filter{MaxMinutes: 30, Tag: "vegan"}, []string{"Porridge"}},
		"nothing":           {Filter{Tag: "dessert"}, []string{}},
	} {
		t.Run(name, func(t *testing.T) {
			got := []string{}
			for _, recipe := range book.Find(test.filter) {
				got = append(got, recipe.Title)
			}
			if !slices.Equal(got, test.want) {
				t.Errorf("got %q, want %q", got, test.want)
			}
		})
	}
}
