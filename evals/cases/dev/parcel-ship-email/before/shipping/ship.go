package shipping

import (
	"context"
	"time"
)

// Parcel is one shipment of an order.
type Parcel struct {
	ID        string
	OrderID   string
	Email     string
	Phone     string
	Tracking  string
	ShippedAt time.Time
}

// Store keeps parcels.
type Store interface {
	MarkShipped(ctx context.Context, id, tracking string, at time.Time) (Parcel, error)
}

// Service ships parcels.
type Service struct {
	Store Store
	Now   func() time.Time
}

// Ship records that the parcel id left the warehouse with the tracking number tracking.
func (s *Service) Ship(ctx context.Context, id, tracking string) error {
	_, err := s.Store.MarkShipped(ctx, id, tracking, s.Now())
	return err
}
