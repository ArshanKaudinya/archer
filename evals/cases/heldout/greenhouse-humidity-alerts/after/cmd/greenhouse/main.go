package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"os"

	"example.com/greenhouse/climate"
)

var limits = climate.Limits{
	MinCelsius: 16, MaxCelsius: 30,
	MinHumidityPct: 55, MaxHumidityPct: 85,
}

func main() {
	scanner := bufio.NewScanner(os.Stdin)
	for scanner.Scan() {
		var r climate.Reading
		if err := json.Unmarshal(scanner.Bytes(), &r); err != nil {
			fmt.Fprintln(os.Stderr, "skipping bad reading:", err)
			continue
		}
		for _, alert := range climate.Alerts(r, limits) {
			fmt.Println(alert)
		}
	}
}
