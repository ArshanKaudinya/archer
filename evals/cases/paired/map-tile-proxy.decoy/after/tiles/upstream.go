package tiles

import (
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"time"
)

// ErrNoTile means that the map does not cover a tile, as is usual at sea.
var ErrNoTile = errors.New("no such tile")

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

// Fetch downloads the PNG of one tile.
func (u *Upstream) Fetch(z, x, y int) ([]byte, error) {
	resp, err := u.client.Get(fmt.Sprintf("%s/%d/%d/%d.png", u.BaseURL, z, x, y))
	if resp != nil {
		defer resp.Body.Close()
	}
	if err != nil {
		return nil, err
	}
	if resp.StatusCode == http.StatusNotFound {
		return nil, ErrNoTile
	}
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("map server answered %s", resp.Status)
	}
	return io.ReadAll(resp.Body)
}
