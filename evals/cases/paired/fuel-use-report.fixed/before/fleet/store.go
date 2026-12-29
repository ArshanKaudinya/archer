package fleet

import (
	"database/sql"
	"time"
)

// Fill is one visit to the pump.
type Fill struct {
	ID     int64
	Litres float64
	// Metres driven since the fill before, or since delivery, from the vehicle's tracker.
	Metres int64
}

type Store struct {
	db *sql.DB
}

func NewStore(db *sql.DB) *Store {
	db.SetMaxOpenConns(5)
	return &Store{db: db}
}

func (s *Store) AddFill(vehicleID int64, fill Fill, at time.Time) error {
	_, err := s.db.Exec(
		"INSERT INTO fills (vehicle_id, litres, metres, filled_at) VALUES ($1, $2, $3, $4)",
		vehicleID, fill.Litres, fill.Metres, at,
	)
	return err
}
