package shard

import "testing"

func TestHash32MatchesTheFNV1aReference(t *testing.T) {
	for key, want := range map[string]uint32{"": 0x811c9dc5, "a": 0xe40c292c, "foobar": 0xbf9cf968} {
		if got := hash32(key); got != want {
			t.Errorf("hash32(%q) = %#x, want %#x", key, got, want)
		}
	}
}

func TestForStaysInRange(t *testing.T) {
	for _, key := range []string{"", "user:1", "user:2", "émoji ✓"} {
		if shard := For(key, 7); shard < 0 || shard >= 7 {
			t.Errorf("For(%q, 7) = %d", key, shard)
		}
	}
}
