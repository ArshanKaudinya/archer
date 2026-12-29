package webhook

import (
	"context"
	"time"
)

const (
	attempts  = 4
	firstWait = 500 * time.Millisecond
)

// wait sleeps before retry number n, counted from 1, twice as long each time. It returns
// early with the context's error when ctx ends.
func wait(ctx context.Context, n int) error {
	timer := time.NewTimer(firstWait << (n - 1))
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return nil
	}
}
