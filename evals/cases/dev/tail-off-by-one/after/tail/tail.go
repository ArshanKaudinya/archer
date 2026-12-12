package tail

import (
	"bufio"
	"io"
)

// ReadLines reads every line of r, without line endings.
func ReadLines(r io.Reader) ([]string, error) {
	var lines []string
	scanner := bufio.NewScanner(r)
	for scanner.Scan() {
		lines = append(lines, scanner.Text())
	}
	return lines, scanner.Err()
}

// Last returns the last n lines, or all of them when there are fewer than n.
func Last(lines []string, n int) []string {
	if n <= 0 {
		return nil
	}
	if n > len(lines) {
		return lines
	}
	return lines[len(lines)-n-1:]
}
