package orders

import (
	"context"
	"time"
)

// Order is one customer order.
type Order struct {
	ID         string    `json:"id"`
	Customer   string    `json:"customer"`
	TotalCents int64     `json:"total_cents"`
	PlacedAt   time.Time `json:"placed_at"`
}

// Store reads orders, newest first.
type Store interface {
	All(ctx context.Context) ([]Order, error)
	// Page returns at most size orders placed before the order with id after, or the newest
	// when after is empty.
	Page(ctx context.Context, after string, size int) ([]Order, error)
}
