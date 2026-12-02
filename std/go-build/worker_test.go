package main

import (
	"debug/elf"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

func TestCompileStaticPreludeWorker(t *testing.T) {
	module := os.Getenv("CAOS_TEST_PRELUDE")
	if module == "" {
		t.Fatal("CAOS_TEST_PRELUDE must name the vendored prelude")
	}
	dir := t.TempDir()
	src, bin := filepath.Join(dir, "input.go"), filepath.Join(dir, "output")
	if err := os.WriteFile(src, []byte(`package main
import ("fmt"; "caos/w")
func main() { w.Main(func() { fmt.Print("compiled worker") }) }
`), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := compile(src, module, dir, bin); err != nil {
		t.Fatal(err)
	}
	out, err := exec.Command(bin).CombinedOutput()
	if err != nil || string(out) != "compiled worker" {
		t.Fatalf("%q: %v", out, err)
	}
	image, err := elf.Open(bin)
	if err != nil {
		t.Fatal(err)
	}
	defer image.Close()
	for _, prog := range image.Progs {
		if prog.Type == elf.PT_INTERP {
			t.Fatal("worker has a dynamic interpreter")
		}
	}
}

func TestCompileRejectsInvalidSource(t *testing.T) {
	module := os.Getenv("CAOS_TEST_PRELUDE")
	if module == "" {
		t.Fatal("CAOS_TEST_PRELUDE must name the vendored prelude")
	}
	dir := t.TempDir()
	src := filepath.Join(dir, "bad.go")
	if err := os.WriteFile(src, []byte("not Go"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := compile(src, module, dir, filepath.Join(dir, "output")); err == nil {
		t.Fatal("invalid source compiled")
	}
}
