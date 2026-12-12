package pets

import (
	"context"
	"database/sql"
)

// Store reads and writes pets in Postgres.
type Store struct{ DB *sql.DB }

// Get returns sql.ErrNoRows when there is no such pet.
func (s *Store) Get(ctx context.Context, id int64) (Pet, error) {
	var p Pet
	err := s.DB.QueryRowContext(ctx, `SELECT id, name, species FROM pets WHERE id = $1`, id).
		Scan(&p.ID, &p.Name, &p.Species)
	return p, err
}
