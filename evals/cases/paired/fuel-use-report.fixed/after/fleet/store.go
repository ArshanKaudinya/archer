package fleet

import (
	"database/sql"
	"errors"
	"fmt"
	"time"
)

// ErrNoDistance means that the tracker sent nothing for a fill, which someone must correct.
var ErrNoDistance = errors.New("no distance recorded")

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

// Fills lists a vehicle's fills of the month that starts at month.
func (s *Store) Fills(vehicleID int64, month time.Time) ([]Fill, error) {
	rows, err := s.db.Query(
		"SELECT id, litres, metres FROM fills WHERE vehicle_id = $1 AND filled_at >= $2 AND filled_at < $3",
		vehicleID, month, month.AddDate(0, 1, 0),
	)
	if err != nil {
		return nil, err
	}
	var fills []Fill
	for rows.Next() {
		var fill Fill
		if err := rows.Scan(&fill.ID, &fill.Litres, &fill.Metres); err != nil {
			return nil, err
		}
		if fill.Metres <= 0 {
			return nil, fmt.Errorf("fill %d: %w", fill.ID, ErrNoDistance)
		}
		fills = append(fills, fill)
	}
	return fills, rows.Err()
}
