// Command rotate prints the backups in a folder that are too old to keep, one a line.
package main

import (
	"flag"
	"fmt"
	"log"
	"os"
	"time"

	"example.com/rotate/rotate"
)

func main() {
	dir := flag.String("dir", ".", "the folder of the backups")
	days := flag.Int("days", 30, "how many days a backup is kept")
	flag.Parse()

	backups, err := list(*dir)
	if err != nil {
		log.Fatal(err)
	}
	for _, backup := range rotate.Expired(backups, time.Now().AddDate(0, 0, -*days)) {
		fmt.Println(backup.Name)
	}
}

func list(dir string) ([]rotate.Backup, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	var backups []rotate.Backup
	for _, entry := range entries {
		if !entry.Type().IsRegular() {
			continue
		}
		info, err := entry.Info()
		if err != nil {
			return nil, err
		}
		backups = append(backups, rotate.Backup{Name: entry.Name(), TakenAt: info.ModTime()})
	}
	return backups, nil
}
