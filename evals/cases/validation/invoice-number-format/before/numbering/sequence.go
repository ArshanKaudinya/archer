package numbering

import "sync"

// Sequence counts the invoices of each year.
type Sequence struct {
	mu   sync.Mutex
	last map[int]int
}

// NewSequence continues after the last invoice of each year in last.
func NewSequence(last map[int]int) *Sequence {
	copied := make(map[int]int, len(last))
	for year, n := range last {
		copied[year] = n
	}
	return &Sequence{last: copied}
}

// Next returns the number of the next invoice of year.
func (s *Sequence) Next(year int) string {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.last[year]++
	return Format(year, s.last[year])
}
