// Package mirrors checks the download mirrors.
package mirrors

import (
	"context"
	"fmt"
	"net/http"
	"sync"
	"time"
)

const (
	timeout = 5 * time.Second
	// parallel is how many mirrors are asked at the same time.
	parallel = 8
)

// Status is what a mirror answered.
type Status struct {
	URL     string
	Healthy bool
	Detail  string
}

// Check asks every mirror for its health, several at a time, and returns the answers in the
// order of urls.
func Check(ctx context.Context, client *http.Client, urls []string) []Status {
	statuses := make([]Status, len(urls))
	slots := make(chan struct{}, parallel)
	var running sync.WaitGroup
	for i, url := range urls {
		slots <- struct{}{}
		running.Add(1)
		go func() {
			defer running.Done()
			statuses[i] = check(ctx, client, url)
			<-slots
		}()
	}
	running.Wait()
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
