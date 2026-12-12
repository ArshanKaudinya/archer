package main

import (
	"fmt"
	"os"
	"time"

	"example.com/uptime/probe"
)

func main() {
	for _, r := range probe.All(os.Args[1:]) {
		if r.Up {
			fmt.Printf("%-30s up    %s\n", r.Host, r.Latency.Round(time.Millisecond))
		} else {
			fmt.Printf("%-30s DOWN\n", r.Host)
		}
	}
}
