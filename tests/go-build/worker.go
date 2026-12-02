package main

import (
	"caos/w"
	"os/exec"
)

func main() {
	w.Main(func() {
		// A static program with the prelude, running on the toolchain-free pool.
		_, err := exec.LookPath("go")
		w.True(err != nil, "compiled worker unexpectedly runs in the Go image")
		w.Report("go-build: ALL PASS\n")
	})
}
