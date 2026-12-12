package report

import "example.com/tides/stats"

// Summary is what the harbour board shows for one gauge.
type Summary struct {
	Station string
	Median  float64
	Latest  float64
}

// Summarize takes a gauge's levels in metres, oldest first, and needs at least one.
func Summarize(station string, levels []float64) Summary {
	median := stats.Median(levels)
	return Summary{Station: station, Median: median, Latest: levels[len(levels)-1]}
}
