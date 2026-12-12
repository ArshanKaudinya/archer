package main

import (
	"context"
	"database/sql"
	"log"
	"os"
	"time"

	"example.com/renderfarm/queue"
)

func main() {
	db, err := sql.Open("postgres", os.Getenv("DATABASE_URL"))
	if err != nil {
		log.Fatal(err)
	}
	q := &queue.Queue{DB: db}
	for i := 0; i < 4; i++ {
		go work(q)
	}
	select {}
}

func work(q *queue.Queue) {
	for {
		id, ok, err := q.Claim(context.Background())
		if err != nil || !ok {
			time.Sleep(2 * time.Second)
			continue
		}
		log.Printf("rendering job %d", id)
		render(id)
	}
}
