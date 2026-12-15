// tests/go-build — a WORKER test: no client, no repo.
//
// std/go-build compiles a Go worker to a binary, and std/image-with-worker
// makes that binary an image's /worker. Covers:
//
//   - one file (./greeter.go, which imports `caos/w`) builds to an executable
//     blob;
//   - baked onto an image with no /worker and NO GO TOOLCHAIN
//     (std/llm-step-runtime), it runs as that image's worker: the binary is
//     static, and reads its args and writes its result like any worker;
//   - a directory (./multi: two files and a subpackage) builds too, and caos'
//     metadata in it is left out.
//
// Staged: a run cannot be waited on, so each assertion is the `then` of the run
// it is about.
package main

import (
	"bytes"
	"os"
	"os/exec"
	"strings"

	"caos/w"
)

// next is this test curried for a stage, the `then` of a run. EVERYTHING A
// LATER STAGE READS IS FORWARDED: `base` is the reserved base entry, not this
// job's ArgTree.
func next(stage string) string {
	return w.Caos("curry", "--base:@=/cas/args/base", "--worker1:@=/cas/args/worker1",
		"--stage="+stage, "--test-salt:@=/cas/args/test-salt",
		"--go-build:@=/cas/args/go-build", "--image-with-worker:@=/cas/args/image-with-worker",
		"--runtime:@=/cas/args/runtime", "--greeter:@=/cas/args/greeter", "--multi:@=/cas/args/multi")
}

// then runs a request and checks it in stage `stage`.
func then(stage, request string) {
	w.Caos("run-request-then", request, "--then:hash="+next(stage))
}

// build compiles the source at `src`. `--test-salt` is folded into the
// request, so a fresh one compiles again instead of answering from the memo
// (tests/rust-worker says why a worker test does this itself).
func build(src, stage string) {
	then(stage, w.Caos("prepare-request", "--base:@=/cas/args/go-build", "--src:@="+src,
		"--test-salt:@=/cas/args/test-salt"))
}

// built is the build's result, which must be a blob holding an ELF file. Its
// mode says nothing: a result that is a bare blob has no tree entry to carry an
// exec bit, so whoever installs the binary sets it (std/image-with-worker does).
func built() string {
	const r = "/cas/args/result"
	w.Get(r)
	w.True(w.Check(os.Lstat(r)).Mode().IsRegular(), "the build's result is not a blob")
	w.True(bytes.HasPrefix(w.Check(os.ReadFile(r)), []byte("\x7fELF")), "the build's result is not an ELF file")
	return r
}

func main() {
	w.Main(func() {
		stage := ""
		if w.Exists("/cas/args/stage") {
			stage = strings.TrimSpace(w.Read("/cas/args/stage"))
		}
		switch stage {
		case "":
			w.Step("build one file")
			build("/cas/args/greeter", "built")

		case "built":
			binary := built()
			w.Step("ok: an executable blob")

			w.Step("bake it onto an image with no /worker")
			then("baked", w.Caos("prepare-request", "--base:@=/cas/args/image-with-worker",
				"--image:@=/cas/args/runtime", "--worker:@="+binary))

		case "baked":
			w.Step("run the baked image")
			then("ran", w.Caos("prepare-request", "--base:@=/cas/args/result", "--name=caos"))

		case "ran":
			got := w.Read("/cas/args/result")
			w.True(got == "hello, caos, from a compiled Go worker\n", "the baked worker answered %q", got)
			w.Step("ok: the binary is the image's worker")

			w.Step("build a directory")
			build("/cas/args/multi", "multi")

		case "multi":
			// This one prints and uses no caos, so it runs right here. Installed
			// first: content materialized under /cas is read-only.
			const bin = "/tmp/multi"
			w.Must(os.WriteFile(bin, w.Check(os.ReadFile(built())), 0o755))
			out := string(w.Check(exec.Command(bin).Output()))
			w.True(out == "main, helper and sub/part\n", "the directory build printed %q", out)
			w.Step("ok: every file and the subpackage were compiled in")
			w.Report("go-build: ALL PASS\n")

		default:
			w.True(false, "unknown --stage: %s", stage)
		}
	})
}
