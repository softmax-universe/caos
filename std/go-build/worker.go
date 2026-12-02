// Compile a single-file worker against the same prelude as std/go. The
// factory is memoized on source, compiler image and output runner; running its
// result does not copy /gomod or invoke Go again.
package main

import (
	"os"
	"os/exec"
	"path/filepath"

	"caos/w"
)

func compile(src, module, dir, bin string) error {
	if err := exec.Command("cp", "-RL", module+"/.", dir).Run(); err != nil {
		return err
	}
	source, err := os.ReadFile(src)
	if err != nil {
		return err
	}
	if err := os.WriteFile(filepath.Join(dir, "worker1.go"), source, 0o644); err != nil {
		return err
	}
	cmd := exec.Command("go", "build", "-trimpath", "-o", bin, "worker1.go")
	cmd.Dir = dir
	cmd.Env = append(os.Environ(), "CGO_ENABLED=0", "GOTOOLCHAIN=local", "GOPROXY=off")
	cmd.Stdout, cmd.Stderr = os.Stderr, os.Stderr
	return cmd.Run()
}

func main() {
	w.Main(func() {
		const src = "/cas/args/src"
		w.Get(src)
		dir := w.Check(os.MkdirTemp("", "go-build-"))
		defer os.RemoveAll(dir)
		bin := filepath.Join(dir, "worker")
		w.Must(compile(src, "/gomod", dir, bin))
		w.Put(bin, "/cas/go-worker")
		runner := "/cas/args/runner"
		if w.Exists("/cas/args/output-runner") {
			runner = "/cas/args/output-runner"
		}
		image := w.Caos("curry", "--base:@="+runner, "--worker1:@=/cas/go-worker")
		w.Caos("get-hash", image, "/cas/out")
	})
}
