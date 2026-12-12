package mirrors

import (
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"
)

var client = &http.Client{Timeout: 10 * time.Second}

// Lag fetches a mirror's TIMESTAMP file and says how far the mirror is behind now.
func Lag(base string, now time.Time) (time.Duration, error) {
	resp, err := client.Get(base + "/TIMESTAMP")
	if err != nil {
		return 0, err
	}
	if resp.StatusCode != http.StatusOK {
		return 0, fmt.Errorf("TIMESTAMP answered %s", resp.Status)
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(io.LimitReader(resp.Body, 64))
	if err != nil {
		return 0, err
	}
	stamp, err := time.Parse(time.RFC3339, strings.TrimSpace(string(body)))
	if err != nil {
		return 0, fmt.Errorf("TIMESTAMP is not a time: %w", err)
	}
	return now.Sub(stamp), nil
}
