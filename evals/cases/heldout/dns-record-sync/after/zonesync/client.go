package zonesync

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"log"
	"net/http"
	"net/url"
	"time"
)

// Record is one DNS record as the provider's API names its fields.
type Record struct {
	Name  string `json:"name"`
	Type  string `json:"type"`
	Value string `json:"content"`
	TTL   int    `json:"ttl"`
}

// Client talks to the DNS provider's HTTP API.
type Client struct {
	BaseURL string
	Token   string
	HTTP    *http.Client
}

// Put creates or replaces a record in a zone.
func (c *Client) Put(ctx context.Context, zone string, rec Record) error {
	body, err := json.Marshal(rec)
	if err != nil {
		return err
	}
	endpoint := fmt.Sprintf("%s/v1/zones/%s/records?api_token=%s",
		c.BaseURL, url.PathEscape(zone), url.QueryEscape(c.Token))
	req, err := http.NewRequestWithContext(ctx, http.MethodPut, endpoint, bytes.NewReader(body))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	log.Printf("zonesync: PUT %s %s %s -> %s", endpoint, rec.Type, rec.Name, rec.Value)
	start := time.Now()
	resp, err := c.HTTP.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	log.Printf("zonesync: %s in %s", resp.Status, time.Since(start).Round(time.Millisecond))
	if resp.StatusCode >= 300 {
		return fmt.Errorf("putting %s %s in %s: %s", rec.Type, rec.Name, zone, resp.Status)
	}
	return nil
}
