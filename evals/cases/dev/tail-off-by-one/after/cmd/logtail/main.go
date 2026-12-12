package main

import (
	"flag"
	"fmt"
	"os"

	"example.com/logtail/tail"
)

func main() {
	count := flag.Int("n", 10, "how many lines to print")
	flag.Parse()
	if flag.NArg() != 1 {
		fmt.Fprintln(os.Stderr, "usage: logtail [-n count] <file>")
		os.Exit(2)
	}
	file, err := os.Open(flag.Arg(0))
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	defer file.Close()
	lines, err := tail.ReadLines(file)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	for _, line := range tail.Last(lines, *count) {
		fmt.Println(line)
	}
}
