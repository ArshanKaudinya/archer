// Package webhook tells shops about changes to their shipments.
package webhook

import "encoding/json"

// Event is one change to a shipment. Receivers drop an event whose ID they have seen.
type Event struct {
	ID       string `json:"id"`
	Shipment string `json:"shipment"`
	Status   string `json:"status"`
}

func (e Event) payload() ([]byte, error) {
	return json.Marshal(e)
}
