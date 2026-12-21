package main

import (
	"log"
	"net"

	"example.com/collector/ingest"
)

func main() {
	conn, err := net.ListenPacket("udp", ":8125")
	if err != nil {
		log.Fatal(err)
	}
	log.Fatal(ingest.Serve(conn, func(metric ingest.Metric) {
		log.Printf("%s %s %g %v", metric.Type, metric.Name, metric.Value, metric.Tags)
	}))
}
