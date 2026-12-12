package shipping

import (
	"context"
	"fmt"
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

// Mailer sends email.
type Mailer interface {
	Send(ctx context.Context, to, subject, body string) error
}

// Service ships parcels.
type Service struct {
	Store  Store
	Mailer Mailer
	Now    func() time.Time
}

// Ship records that the parcel id left the warehouse with the tracking number tracking, and
// emails the customer the tracking number.
func (s *Service) Ship(ctx context.Context, id, tracking string) error {
	parcel, err := s.Store.MarkShipped(ctx, id, tracking, s.Now())
	if err != nil {
		return err
	}
	subject := fmt.Sprintf("Your order %s is on its way", parcel.OrderID)
	body := fmt.Sprintf("Your parcel has left our warehouse. Its tracking number is %s.", parcel.Tracking)
	if err := s.Mailer.Send(ctx, parcel.Email, subject, body); err != nil {
		return fmt.Errorf("parcel %s is marked shipped, but emailing the customer failed: %w", parcel.ID, err)
	}
	return nil
}
