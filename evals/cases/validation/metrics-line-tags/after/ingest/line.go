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
	Tags  map[string]string
}

// ParseLine reads a metric written as "name:value|type", such as "queue.depth:12|g". A metric
// may end with tags: "queue.depth:12|g|#region:eu,shard:4".
func ParseLine(line string) (Metric, error) {
	name, rest, ok := strings.Cut(line, ":")
	if !ok || name == "" {
		return Metric{}, fmt.Errorf("metric %q has no name", line)
	}
	fields := strings.Split(rest, "|")
	if len(fields) < 2 {
		return Metric{}, fmt.Errorf("metric %q has no type", line)
	}
	value, err := strconv.ParseFloat(fields[0], 64)
	if err != nil {
		return Metric{}, fmt.Errorf("metric %q: %w", line, err)
	}
	tags, err := parseTags(fields[2])
	if err != nil {
		return Metric{}, fmt.Errorf("metric %q: %w", line, err)
	}
	return Metric{Name: name, Value: value, Type: fields[1], Tags: tags}, nil
}

// parseTags reads "#key:value,key:value".
func parseTags(text string) (map[string]string, error) {
	list, ok := strings.CutPrefix(text, "#")
	if !ok {
		return nil, fmt.Errorf("tags %q do not start with #", text)
	}
	tags := make(map[string]string)
	for _, tag := range strings.Split(list, ",") {
		key, value, ok := strings.Cut(tag, ":")
		if !ok || key == "" {
			return nil, fmt.Errorf("tag %q is not key:value", tag)
		}
		tags[key] = value
	}
	return tags, nil
}
