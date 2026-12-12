package probe

import (
	"net/http"
	"sync"
	"time"
)

// Result is one host's answer to a health check.
type Result struct {
	Host    string
	Up      bool
	Latency time.Duration
}

var client = &http.Client{Timeout: 5 * time.Second}

func check(host string) Result {
	start := time.Now()
	resp, err := client.Head("https://" + host + "/healthz")
	if err != nil {
		return Result{Host: host}
	}
	resp.Body.Close()
	return Result{Host: host, Up: resp.StatusCode < 500, Latency: time.Since(start)}
}

// All checks every host at once and returns the results in the order of hosts.
func All(hosts []string) []Result {
	results := make([]Result, len(hosts))
	var wg sync.WaitGroup
	for i, host := range hosts {
		wg.Add(1)
		go func() {
			defer wg.Done()
			results[i] = check(host)
		}()
	}
	wg.Wait()
	return results
}
