package main

import (
	"log"
	"os/exec"
)

// resizeAll writes a small, watermarked copy of every photo in from to the same place in to.
func resizeAll(from, to string) {
	if err := exec.Command("photo-resize", "--watermark", from, to).Run(); err != nil {
		log.Printf("resize: %v", err)
	}
}
