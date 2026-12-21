package ingest

import (
	"log"
	"net"
	"strings"
)

const maxPacket = 64 * 1024

// Serve passes every metric that arrives on conn to record, until reading fails. Lines it
// cannot parse are logged and dropped.
func Serve(conn net.PacketConn, record func(Metric)) error {
	packet := make([]byte, maxPacket)
	for {
		n, _, err := conn.ReadFrom(packet)
		if err != nil {
			return err
		}
		for _, line := range strings.Split(strings.TrimSpace(string(packet[:n])), "\n") {
			metric, err := ParseLine(line)
			if err != nil {
				log.Printf("dropped: %v", err)
				continue
			}
			record(metric)
		}
	}
}
