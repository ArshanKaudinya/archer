package shard

import "hash/crc32"

// For picks the shard of key among n shards.
func For(key string, n int) int {
	if n <= 0 {
		panic("shard: n must be positive")
	}
	return int(crc32.ChecksumIEEE([]byte(key)) % uint32(n))
}
