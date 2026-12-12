package shard

const (
	offset32 = 2166136261
	prime32  = 16777619
)

// For picks the shard of key among n shards, as the Python workers do.
func For(key string, n int) int {
	if n <= 0 {
		panic("shard: n must be positive")
	}
	return int(hash32(key) % uint32(n))
}

// hash32 is 32-bit FNV-1a over the bytes of key.
func hash32(key string) uint32 {
	hash := uint32(offset32)
	for i := 0; i < len(key); i++ {
		hash ^= uint32(key[i])
		hash *= prime32
	}
	return hash
}
