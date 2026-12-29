package numbering

import "testing"

func TestFormatPads(t *testing.T) {
	if got := Format(2025, 17); got != "2025-00017" {
		t.Errorf("got %q", got)
	}
}

func TestParseReadsPaddedAndOldNumbers(t *testing.T) {
	for _, number := range []string{"2025-00017", "2025-17"} {
		year, n, err := Parse(number)
		if year != 2025 || n != 17 || err != nil {
			t.Errorf("Parse(%q) = %d, %d, %v", number, year, n, err)
		}
	}
}

func TestParseRefusesOtherText(t *testing.T) {
	for _, number := range []string{"", "2025", "2025-", "x-17"} {
		if _, _, err := Parse(number); err == nil {
			t.Errorf("Parse(%q) gave no error", number)
		}
	}
}
