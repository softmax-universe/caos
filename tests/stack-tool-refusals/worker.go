// tests/stack-tool-refusals — a WORKER test: no client, no repo, no stack.
//
// std/caos-build and std/caos-test answer under the root contract
// (design/tool-contract.md): `{stdout, failed?}`, with `failed` the verdict and
// the words in `stdout` never read for one. Covered here without a stack,
// because neither case reaches the daemon:
//
//   - no `root` at all is a REFUSAL: `failed` is set, and stdout says what root is
//   - a root that is not the caos tree is a CLEAN answer: no `failed`, and stdout
//     says there is nothing here to build or test
//
// Staged: a run cannot be waited on, so each assertion is the `then` of the run
// it is about.
package main

import (
	"os"
	"strings"

	"caos/w"
)

// next is this test curried for a stage, the `then` of a run. Everything a
// later stage reads is forwarded: `base` is the reserved base entry.
func next(stage string) string {
	return w.Caos("curry", "--base:@=/cas/args/base", "--worker1:@=/cas/args/worker1",
		"--stage="+stage, "--test-salt:@=/cas/args/test-salt",
		"--build:@=/cas/args/build", "--test:@=/cas/args/test")
}

// call runs `tool` (an arg name: build or test), with `root` bound when it is
// not "", and checks the result in stage `then`.
func call(tool, root, then string) {
	args := []string{"prepare-request", "--base:@=/cas/args/" + tool, "--test-salt:@=/cas/args/test-salt"}
	if root != "" {
		args = append(args, "--root:@="+root)
	}
	w.Caos("run-request-then", w.Caos(args...), "--then:hash="+next(then))
}

// notCaos is a tree with no flake.nix: any repository but caos.
func notCaos() string {
	const dir = "/tmp/not-caos"
	w.Must(os.MkdirAll(dir, 0o755))
	w.Must(os.WriteFile(dir+"/README", []byte("not caos\n"), 0o644))
	w.Put(dir, "/cas/not-caos")
	return "/cas/not-caos"
}

// answer is the run's `{stdout, failed?}`.
func answer() (stdout string, failed bool) {
	const r = "/cas/args/result"
	w.Get(r)
	w.True(w.Check(os.Lstat(r)).IsDir(), "the answer is not a {stdout, failed?} tree")
	w.True(w.Exists(r+"/stdout"), "the answer has no stdout")
	return w.Read(r + "/stdout"), w.Exists(r + "/failed")
}

func refused(tool string) {
	stdout, failed := answer()
	w.True(failed, "%s with no root was not refused: %q", tool, stdout)
	w.True(strings.Contains(stdout, "nothing is at the root path"), "%s's refusal does not say why: %q", tool, stdout)
	w.Step("ok: " + tool + " with no root is refused")
}

func clean(tool string) {
	stdout, failed := answer()
	w.True(!failed, "%s on a tree that is not caos marked the call failed: %q", tool, stdout)
	w.True(strings.Contains(stdout, "specific to the caos codebase"), "%s does not say why: %q", tool, stdout)
	w.Step("ok: " + tool + " on a tree that is not caos answers cleanly")
}

func main() {
	w.Main(func() {
		stage := ""
		if w.Exists("/cas/args/stage") {
			stage = strings.TrimSpace(w.Read("/cas/args/stage"))
		}
		switch stage {
		case "":
			w.Step("caos-build with no root")
			call("build", "", "build-no-root")
		case "build-no-root":
			refused("caos-build")
			call("build", notCaos(), "build-not-caos")
		case "build-not-caos":
			clean("caos-build")
			call("test", "", "test-no-root")
		case "test-no-root":
			refused("caos-test")
			call("test", notCaos(), "test-not-caos")
		case "test-not-caos":
			clean("caos-test")
			w.Report("stack-tool-refusals: ALL PASS\n")
		default:
			w.True(false, "unknown --stage: %s", stage)
		}
	})
}
