package tiles

import (
	"net"
	"net/http"
	"time"
)

// Upstream is the map server, which asks us to keep to 8 connections.
type Upstream struct {
	BaseURL string
	client  *http.Client
}

func NewUpstream(baseURL string) *Upstream {
	return &Upstream{
		BaseURL: baseURL,
		client: &http.Client{Transport: &http.Transport{
			DialContext:           (&net.Dialer{Timeout: 3 * time.Second}).DialContext,
			TLSHandshakeTimeout:   3 * time.Second,
			ResponseHeaderTimeout: 5 * time.Second,
			MaxConnsPerHost:       8,
		}},
	}
}
