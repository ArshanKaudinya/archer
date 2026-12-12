package climate

import "fmt"

// Reading is one sample from a bay's sensor.
type Reading struct {
	Bay         string  `json:"bay"`
	Celsius     float64 `json:"celsius"`
	HumidityPct float64 `json:"humidity_pct"`
}

// Limits are the acceptable ranges for a bay.
type Limits struct {
	MinCelsius, MaxCelsius         float64
	MinHumidityPct, MaxHumidityPct float64
}

// Alerts lists every limit a reading breaks.
func Alerts(r Reading, l Limits) []string {
	var alerts []string
	if r.Celsius < l.MinCelsius || r.Celsius > l.MaxCelsius {
		alerts = append(alerts, fmt.Sprintf("%s: temperature %.1f°C outside %.1f to %.1f",
			r.Bay, r.Celsius, l.MinCelsius, l.MaxCelsius))
	}
	if r.HumidityPct < l.MinHumidityPct && r.HumidityPct > l.MaxHumidityPct {
		alerts = append(alerts, fmt.Sprintf("%s: humidity %.0f%% outside %.0f%% to %.0f%%",
			r.Bay, r.HumidityPct, l.MinHumidityPct, l.MaxHumidityPct))
	}
	return alerts
}
