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
	err := s.DB.QueryRowContext(ctx, `SELECT id, name, species, status FROM pets WHERE id = $1`, id).
		Scan(&p.ID, &p.Name, &p.Species, &p.Status)
	return p, err
}

// SetStatus returns sql.ErrNoRows when there is no such pet.
func (s *Store) SetStatus(ctx context.Context, id int64, status Status) error {
	result, err := s.DB.ExecContext(ctx, `UPDATE pets SET status = $1 WHERE id = $2`, status, id)
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err != nil {
		return err
	}
	if n == 0 {
		return sql.ErrNoRows
	}
	return nil
}
