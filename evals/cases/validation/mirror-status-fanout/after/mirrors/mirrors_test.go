package mirrors

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strconv"
	"testing"
)

func TestCheckKeepsTheOrderOfTheMirrors(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/3" {
			w.WriteHeader(http.StatusServiceUnavailable)
		}
	}))
	defer server.Close()
	var urls []string
	for i := range 20 {
		urls = append(urls, server.URL+"/"+strconv.Itoa(i))
	}

	statuses := Check(context.Background(), server.Client(), urls)

	for i, status := range statuses {
		if status.URL != urls[i] || status.Healthy != (i != 3) {
			t.Errorf("mirror %d: got %+v", i, status)
		}
	}
}
