// Package ingest reads metrics sent as lines of text over UDP.
package ingest

import (
	"fmt"
	"strconv"
	"strings"
)

// Metric is one measurement.
type Metric struct {
	Name  string
	Value float64
	Type  string
}

// ParseLine reads a metric written as "name:value|type", such as "queue.depth:12|g".
func ParseLine(line string) (Metric, error) {
	name, rest, ok := strings.Cut(line, ":")
	if !ok || name == "" {
		return Metric{}, fmt.Errorf("metric %q has no name", line)
	}
	number, kind, ok := strings.Cut(rest, "|")
	if !ok {
		return Metric{}, fmt.Errorf("metric %q has no type", line)
	}
	value, err := strconv.ParseFloat(number, 64)
	if err != nil {
		return Metric{}, fmt.Errorf("metric %q: %w", line, err)
	}
	return Metric{Name: name, Value: value, Type: kind}, nil
}
