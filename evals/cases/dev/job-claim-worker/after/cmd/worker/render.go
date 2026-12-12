package main

import (
	"os/exec"
	"strconv"
)

func render(id int64) error {
	return exec.Command("/usr/local/bin/render-job", strconv.FormatInt(id, 10)).Run()
}
