// tests/stack-publish-merged — a WORKER test of std/stack-publish's refusal of
// a layer whose PR has merged and has no open PR (the case that, unchecked,
// opens a new PR for work already on the trunk). Each case runs a stage
// directly, on a state and on the batch answer GitHub would have given for
// it; no remote is read.
//
//   - dry run: a layer with only a merged PR is reported as one the call would
//     refuse, and the layer with an open PR is not.
//   - push: the same state is refused, before anything is pushed, saying what
//     to do.
//   - not refused: a branch reused after its PR merged has an open PR again,
//     and a PR closed without merging is no reason to refuse.
//
// Staged: each case is checked in the `then` of its own run.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"strconv"
	"strings"

	"caos/w"
)

func salt() string { return strings.TrimSpace(w.Read("/cas/args/test-salt")) }

type layer struct {
	Name   string `json:"name"`
	Branch string `json:"branch"`
	Base   string `json:"base"`
	Title  string `json:"title"`
	Body   string `json:"body"`
	Commit string `json:"commit"`
}

type pr = map[string]any

var (
	merged = pr{"number": 7, "state": "closed", "merged_at": "2026-01-01T00:00:00Z"}
	opened = pr{"number": 9, "state": "open", "merged_at": nil}
	unused = pr{"number": 3, "state": "closed", "merged_at": nil}
)

func next(stage int) string {
	return w.Caos("curry", "--base:@=/cas/args/base", "--worker1:@=/cas/args/worker1",
		"--stage="+strconv.Itoa(stage), "--test-salt:@=/cas/args/test-salt",
		"--stack-publish:@=/cas/args/stack-publish")
}

// launch runs `stage` of stack-publish on a two-layer state, with the pull
// requests GitHub lists for each layer's branch.
func launch(i int, stage string, first, second []pr) {
	w.Step(fmt.Sprintf("case %d", i))
	layers := []layer{
		{Name: "01-a", Branch: "a", Base: "main", Title: "A", Commit: strings.Repeat("a", 40)},
		{Name: "02-b", Branch: "b", Base: "a", Title: "B", Commit: strings.Repeat("b", 40)},
	}
	state := map[string]any{"repository": "https://github.com/o/r.git", "trunk": "main",
		"owner": "o", "repo": "r", "link": true, "layers": layers}
	w.Must(os.WriteFile("/tmp/state", w.Check(json.Marshal(state)), 0o644))
	w.Put("/tmp/state", "/cas/state")
	answer := []any{
		map[string]any{"op": "api", "ok": true, "status": 200, "body": map[string]any{"name": "r", "owner": map[string]any{"login": "o"}}},
		map[string]any{"op": "head", "ok": true, "head": strings.Repeat("1", 40)},
		map[string]any{"op": "head", "ok": true, "head": strings.Repeat("2", 40)},
	}
	for _, list := range [][]pr{first, second} {
		answer = append(answer, map[string]any{"op": "api", "ok": true, "status": 200, "body": list})
	}
	w.Must(os.WriteFile("/tmp/answer", w.Check(json.Marshal(answer)), 0o644))
	w.Put("/tmp/answer", "/cas/answer")
	request := w.Caos("prepare-request", "--base:@=/cas/args/stack-publish", "--stage="+stage,
		"--state:@=/cas/state", "--result:@=/cas/answer",
		"--request-id=stack-publish-merged-"+salt()+"-"+strconv.Itoa(i))
	w.Caos("run-request-then", request, "--then:hash="+next(i))
}

func main() {
	w.Main(func() {
		if !w.Exists("/cas/args/stage") {
			launch(0, "dry", []pr{merged}, []pr{opened})
			return
		}
		const r = "/cas/args/result"
		w.Get(r)
		out := w.Read(r + "/stdout")
		fmt.Fprintf(os.Stderr, "%s", out)
		failed := w.Exists(r + "/failed")
		contains := func(claim string, phrases ...string) {
			for _, p := range phrases {
				w.True(strings.Contains(out, p), "%s does not say %q:\n%s", claim, p, out)
			}
		}
		switch stage := strings.TrimSpace(w.Read("/cas/args/stage")); stage {
		case "0":
			w.True(!failed, "a dry run failed:\n%s", out)
			contains("case 0", "stack-publish would refuse: 01-a (branch a): PR #7 is merged and none is open", "caos-std/stack-sync")
			w.True(!strings.Contains(out, "02-b (branch b)"), "the layer with an open PR was reported:\n%s", out)
			launch(1, "push", []pr{merged}, []pr{opened})
		case "1":
			w.True(failed, "a merged layer with no open PR was not refused:\n%s", out)
			contains("case 1", "stack-publish refused; nothing was pushed: 01-a (branch a): PR #7 is merged and none is open",
				"caos-std/stack-sync", "caos-std/move-sed")
			launch(2, "dry", []pr{opened, merged}, []pr{unused})
		case "2":
			w.True(!failed, "a dry run failed:\n%s", out)
			w.True(!strings.Contains(out, "would refuse"), "a branch with an open PR, or a closed unmerged one, was refused:\n%s", out)
			contains("case 2", "01-a", "02-b")
			w.Report("stack-publish-merged: ALL PASS\n")
		default:
			w.True(false, "unknown stage %q", stage)
		}
	})
}
