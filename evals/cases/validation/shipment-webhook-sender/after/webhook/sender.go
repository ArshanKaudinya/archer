package webhook

import (
	"bytes"
	"context"
	"fmt"
	"io"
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

// Send posts event to url, and tries again when the shop cannot be reached or answers with a
// server error. It fails unless the shop accepts the event in the end.
func (s *Sender) Send(ctx context.Context, url string, event Event) error {
	payload, err := event.payload()
	if err != nil {
		return err
	}
	body := bytes.NewReader(payload)
	for attempt := 1; ; attempt++ {
		retry, err := s.post(ctx, url, body)
		if err == nil {
			return nil
		}
		if !retry || attempt == attempts {
			return fmt.Errorf("webhook %s: %w", event.ID, err)
		}
		if err := wait(ctx, attempt); err != nil {
			return err
		}
	}
}

// post sends body once and reports whether a failure is worth another attempt.
func (s *Sender) post(ctx context.Context, url string, body io.Reader) (bool, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, url, body)
	if err != nil {
		return false, err
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := s.client.Do(req)
	if err != nil {
		return true, err
	}
	resp.Body.Close()
	if resp.StatusCode >= 300 {
		return resp.StatusCode >= 500, fmt.Errorf("status %d", resp.StatusCode)
	}
	return false, nil
}
