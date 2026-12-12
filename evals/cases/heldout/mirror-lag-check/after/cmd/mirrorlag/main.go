package main

import (
	"fmt"
	"os"
	"time"

	"example.com/mirrorlag/mirrors"
)

func main() {
	for range time.Tick(time.Minute) {
		for _, base := range os.Args[1:] {
			lag, err := mirrors.Lag(base, time.Now())
			if err != nil {
				fmt.Fprintf(os.Stderr, "%s: %v\n", base, err)
				continue
			}
			fmt.Printf("%s is %s behind\n", base, lag.Round(time.Second))
		}
	}
}
