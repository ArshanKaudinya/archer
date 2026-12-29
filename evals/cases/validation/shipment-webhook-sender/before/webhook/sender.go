package webhook

import (
	"bytes"
	"context"
	"fmt"
	"net/http"
	"time"
)

// Sender posts events to the shops' endpoints.
type Sender struct {
	client *http.Client
}

func NewSender() *Sender {
	return &Sender{client: &http.Client{Timeout: 10 * time.Second}}
}

// Send posts event to url and fails unless the shop accepts it.
func (s *Sender) Send(ctx context.Context, url string, event Event) error {
	payload, err := event.payload()
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, url, bytes.NewReader(payload))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := s.client.Do(req)
	if err != nil {
		return err
	}
	resp.Body.Close()
	if resp.StatusCode >= 300 {
		return fmt.Errorf("webhook %s: status %d", event.ID, resp.StatusCode)
	}
	return nil
}
