package ingest

import (
	"reflect"
	"testing"
)

func TestParseLineReadsTags(t *testing.T) {
	metric, err := ParseLine("queue.depth:12|g|#region:eu,shard:4")
	if err != nil {
		t.Fatal(err)
	}
	want := Metric{
		Name:  "queue.depth",
		Value: 12,
		Type:  "g",
		Tags:  map[string]string{"region": "eu", "shard": "4"},
	}
	if !reflect.DeepEqual(metric, want) {
		t.Errorf("got %+v, want %+v", metric, want)
	}
}

func TestParseLineRefusesATagWithoutAValue(t *testing.T) {
	if _, err := ParseLine("queue.depth:12|g|#region"); err == nil {
		t.Error("want an error")
	}
}
