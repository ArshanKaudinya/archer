package rotate

import (
	"slices"
	"testing"
	"time"
)

func day(n int) time.Time {
	return time.Date(2025, time.March, n, 2, 0, 0, 0, time.UTC)
}

func TestExpired(t *testing.T) {
	backups := []Backup{{"c", day(3)}, {"a", day(1)}, {"d", day(9)}, {"b", day(2)}}
	for name, test := range map[string]struct {
		cutoff time.Time
		keep   int
		want   []string
	}{
		"by age alone":             {day(3), 0, []string{"a", "b"}},
		"recent ones do not count": {day(3), 1, []string{"a", "b"}},
		"the newest are kept":      {day(20), 3, []string{"a"}},
		"fewer than the minimum":   {day(20), 5, []string{}},
	} {
		t.Run(name, func(t *testing.T) {
			got := []string{}
			for _, backup := range Expired(backups, test.cutoff, test.keep) {
				got = append(got, backup.Name)
			}
			if !slices.Equal(got, test.want) {
				t.Errorf("got %q, want %q", got, test.want)
			}
		})
	}
	if backups[0].Name != "c" {
		t.Error("the caller's slice was reordered")
	}
}
