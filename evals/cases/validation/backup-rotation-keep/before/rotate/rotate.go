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

// Expired returns the backups taken before cutoff, oldest first.
func Expired(backups []Backup, cutoff time.Time) []Backup {
	var expired []Backup
	for _, backup := range backups {
		if backup.TakenAt.Before(cutoff) {
			expired = append(expired, backup)
		}
	}
	slices.SortFunc(expired, func(a, b Backup) int { return a.TakenAt.Compare(b.TakenAt) })
	return expired
}
