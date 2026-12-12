package queue

import (
	"context"
	"database/sql"
	"errors"
	"sync"
)

// Queue hands out render jobs stored in the jobs table.
type Queue struct {
	DB *sql.DB
	mu sync.Mutex
}

// Claim marks the oldest queued job as running and returns its id, or false when no job
// is queued.
func (q *Queue) Claim(ctx context.Context) (int64, bool, error) {
	q.mu.Lock()
	defer q.mu.Unlock()
	var id int64
	err := q.DB.QueryRowContext(ctx,
		`SELECT id FROM jobs WHERE status = 'queued' ORDER BY id LIMIT 1`).Scan(&id)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, false, nil
	}
	if err != nil {
		return 0, false, err
	}
	_, err = q.DB.ExecContext(ctx, `UPDATE jobs SET status = 'running' WHERE id = $1`, id)
	return id, err == nil, err
}
