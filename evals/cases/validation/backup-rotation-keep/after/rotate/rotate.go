// Package rotate decides which backups to delete.
package rotate

import (
	"slices"
	"time"
)

// Backup is one backup file.
type Backup struct {
	Name    string
	TakenAt time.Time
}

// Expired returns the backups taken before cutoff, oldest first. The newest keep backups are
// never among them, however old they are.
func Expired(backups []Backup, cutoff time.Time, keep int) []Backup {
	oldestFirst := slices.Clone(backups)
	slices.SortFunc(oldestFirst, func(a, b Backup) int { return a.TakenAt.Compare(b.TakenAt) })
	candidates := oldestFirst[:max(len(oldestFirst)-keep, 0)]
	for i, backup := range candidates {
		if !backup.TakenAt.Before(cutoff) {
			return candidates[:i]
		}
	}
	return candidates
}
