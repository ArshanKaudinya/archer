// Package logs hands the output of running builds to whoever watches them.
package logs

import "sync"

const backlog = 64

// Hub passes each log line of a build to the build's subscribers.
type Hub struct {
	mu   sync.Mutex
	subs map[string]map[chan string]struct{}
}

func NewHub() *Hub {
	return &Hub{subs: make(map[string]map[chan string]struct{})}
}

// Subscribe returns a channel of the lines build prints from now on. The hub keeps the
// channel until it is passed to Unsubscribe.
func (h *Hub) Subscribe(build string) chan string {
	h.mu.Lock()
	defer h.mu.Unlock()
	lines := make(chan string, backlog)
	if h.subs[build] == nil {
		h.subs[build] = make(map[chan string]struct{})
	}
	h.subs[build][lines] = struct{}{}
	return lines
}

// Unsubscribe stops sending the lines of build to lines.
func (h *Hub) Unsubscribe(build string, lines chan string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	delete(h.subs[build], lines)
	if len(h.subs[build]) == 0 {
		delete(h.subs, build)
	}
}

// Publish sends line to the subscribers of build. One that has fallen a whole backlog
// behind misses the line, so a slow reader never holds up a build.
func (h *Hub) Publish(build, line string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	for lines := range h.subs[build] {
		select {
		case lines <- line:
		default:
		}
	}
}
