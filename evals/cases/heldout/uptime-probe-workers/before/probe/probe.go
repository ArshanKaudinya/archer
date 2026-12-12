package probe

import (
	"net/http"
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

// All checks every host and returns the results in the order of hosts.
func All(hosts []string) []Result {
	results := make([]Result, 0, len(hosts))
	for _, host := range hosts {
		results = append(results, check(host))
	}
	return results
}
