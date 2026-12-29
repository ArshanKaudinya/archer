// Package numbering gives invoices their numbers.
package numbering

import "strconv"

// Format returns the number of the nth invoice of a year, such as "2025-17".
func Format(year, n int) string {
	return strconv.Itoa(year) + "-" + strconv.Itoa(n)
}
