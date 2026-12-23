package tiles

import "sync"

const maxCached = 4096

// Cache keeps images in memory, and starts over when it is full.
type Cache struct {
	mu     sync.Mutex
	images map[string][]byte
}

func NewCache() *Cache {
	return &Cache{images: map[string][]byte{}}
}

func (c *Cache) Get(key string) ([]byte, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	image, ok := c.images[key]
	return image, ok
}

func (c *Cache) Put(key string, image []byte) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if len(c.images) >= maxCached {
		c.images = map[string][]byte{}
	}
	c.images[key] = image
}
