// Package mirrors checks the download mirrors.
package mirrors

import (
	"context"
	"fmt"
	"net/http"
	"time"
)

const timeout = 5 * time.Second

// Status is what a mirror answered.
type Status struct {
	URL     string
	Healthy bool
	Detail  string
}

// Check asks every mirror for its health, one after the other.
func Check(ctx context.Context, client *http.Client, urls []string) []Status {
	statuses := make([]Status, 0, len(urls))
	for _, url := range urls {
		statuses = append(statuses, check(ctx, client, url))
	}
	return statuses
}

func check(ctx context.Context, client *http.Client, url string) Status {
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodHead, url, nil)
	if err != nil {
		return Status{URL: url, Detail: err.Error()}
	}
	resp, err := client.Do(req)
	if err != nil {
		return Status{URL: url, Detail: err.Error()}
	}
	resp.Body.Close()
	return Status{
		URL:     url,
		Healthy: resp.StatusCode == http.StatusOK,
		Detail:  fmt.Sprintf("status %d", resp.StatusCode),
	}
}
