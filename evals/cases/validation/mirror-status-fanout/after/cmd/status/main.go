// Command status prints the health of the mirrors named on the command line.
package main

import (
	"context"
	"fmt"
	"net/http"
	"os"

	"example.com/mirrors/mirrors"
)

func main() {
	failed := false
	for _, status := range mirrors.Check(context.Background(), http.DefaultClient, os.Args[1:]) {
		fmt.Printf("%-40s %s\n", status.URL, status.Detail)
		failed = failed || !status.Healthy
	}
	if failed {
		os.Exit(1)
	}
}
