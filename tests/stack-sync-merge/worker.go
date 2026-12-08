// tests/stack-sync-merge — a WORKER test of std/stack-sync's `sync` stage, the
// part that does git's work: given what the remote said (in the state, as the
// earlier stages leave it), a stack of real commits is brought up to date and
// returned as a new directory. No remote is read: each case runs the stage
// directly.
//
//   - restack: the trunk moved, so 00-base moves to it; the published 01 is in
//     sync with its branch and is restacked onto the new base by a merge;
//     the unpublished 02 is restacked onto the new 01.
//   - conflict: 01 changed the line the trunk changed, so the sync stops at
//     01, naming the merge to run, and returns 00-base moved and 01 as it was.
//   - replay: 01 and 02 were squash-merged, so the trunk holds their content
//     with no ancestry to them, and 03 edits a line next to the lines they
//     changed. 03 is restacked by replaying its own change (the merge base is
//     02 as it was), which is clean; git's own merge base would conflict.
//   - replay conflict: the squash of 01 differs from 01 in the line 02 edits,
//     so the replay of 02 conflicts, and the failure says it was a replay and
//     names the merge to run with its merge-base.
//   - bottom-heavy: 02 lacks a commit 01 gained since, so the sync refuses
//     before it changes anything, naming the merge to run.
//
// Staged: each case is checked in the `then` of its own run.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"

	"caos/w"
)

var made int

// commit puts a commit of `files` with `parents` into caos and returns its
// hash. The salt keeps each run's commits its own.
func commit(files map[string]string, message string, parents ...string) string {
	made++
	dir := fmt.Sprintf("/tmp/tree-%d", made)
	w.Must(os.MkdirAll(dir, 0o755))
	for name, content := range files {
		w.Must(os.WriteFile(filepath.Join(dir, name), []byte(content), 0o644))
	}
	w.Put(dir, fmt.Sprintf("/cas/tree-%d", made))
	var body strings.Builder
	fmt.Fprintf(&body, "tree %s\n", w.Caos("hash", fmt.Sprintf("/cas/tree-%d", made)))
	for _, p := range parents {
		fmt.Fprintf(&body, "parent %s\n", p)
	}
	fmt.Fprintf(&body, "author t <t@t> 1700000000 +0000\ncommitter t <t@t> 1700000000 +0000\n\n%s (%s)\n",
		message, salt())
	file := fmt.Sprintf("/tmp/commit-%d", made)
	w.Must(os.WriteFile(file, []byte(body.String()), 0o644))
	return w.Caos("put-commit", file, fmt.Sprintf("/cas/commit-%d", made))
}

func salt() string { return strings.TrimSpace(w.Read("/cas/args/test-salt")) }

type layer struct {
	Name   string `json:"name"`
	Branch string `json:"branch"`
	Commit string `json:"commit"`
	Remote string `json:"remote"`
	Merged int64  `json:"merged"`

	// MergeCommit is the trunk commit that PR made, as GitHub reports it.
	MergeCommit string `json:"merge_commit"`
}

// stack puts a stack directory: 00-base, the layers, and the files beside.
func stack(base string, layers []layer, files map[string]string) {
	const dir = "/tmp/stack"
	w.Must(os.RemoveAll(dir))
	w.Must(os.MkdirAll(dir, 0o755))
	link := func(name, hash string) {
		at := "/cas/link-" + name
		w.Caos("get-hash", hash, at)
		w.Must(os.Symlink(at, filepath.Join(dir, name)))
	}
	link("00-base", base)
	for _, l := range layers {
		link(l.Name, l.Commit)
	}
	for name, content := range files {
		w.Must(os.WriteFile(filepath.Join(dir, name), []byte(content), 0o644))
	}
	w.Put(dir, "/cas/stack")
}

// files lists a commit's files with their contents, through git.
func files(hash string) map[string]string {
	const repo = "/tmp/check"
	if _, err := os.Stat(repo); err != nil {
		// `git -C` needs the directory to exist, even for `init`.
		w.Must(os.MkdirAll(repo, 0o755))
		for _, args := range [][]string{{"init", "-q"}, {"remote", "add", "origin", os.Getenv("CAOS_SERVER_URL")}} {
			w.Must(exec.Command("git", append([]string{"-C", repo}, args...)...).Run())
		}
	}
	git := func(args ...string) string {
		out, err := exec.Command("git", append([]string{"-C", repo}, args...)...).CombinedOutput()
		w.True(err == nil, "git %v: %v: %s", args, err, out)
		return string(out)
	}
	git("fetch", "-q", "origin", hash)
	out := map[string]string{}
	for _, name := range strings.Fields(git("ls-tree", "--name-only", hash)) {
		out[name] = git("show", hash+":"+name)
	}
	return out
}

func keys(m map[string]string) string {
	var out []string
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return strings.Join(out, " ")
}

func next(stage int) string {
	return w.Caos("curry", "--base:@=/cas/args/base", "--worker1:@=/cas/args/worker1",
		"--stage="+strconv.Itoa(stage), "--test-salt:@=/cas/args/test-salt",
		"--stack-sync:@=/cas/args/stack-sync", "--want:@=/cas/want")
}

// launch runs the sync stage on a stack, with what the case expects carried
// to its check as `want`.
func launch(i int, base, trunk string, layers []layer, want map[string]string) {
	w.Step(fmt.Sprintf("case %d", i))
	stack(base, layers, map[string]string{
		"00-base.source.json": `{"repository": "https://example.invalid/r.git", "commit": "` + base + `"}` + "\n",
		"01-feature.pr.md":    "Feature\n",
	})
	state := map[string]any{"repository": "https://example.invalid/r.git", "trunk": "main",
		"base": base, "trunk_head": trunk, "layers": layers}
	w.Must(os.WriteFile("/tmp/state", w.Check(json.Marshal(state)), 0o644))
	w.Put("/tmp/state", "/cas/state")
	w.Must(os.WriteFile("/tmp/empty", []byte("[]"), 0o644))
	w.Put("/tmp/empty", "/cas/empty")
	w.Must(os.WriteFile("/tmp/want", w.Check(json.Marshal(want)), 0o644))
	w.Put("/tmp/want", "/cas/want")
	request := w.Caos("prepare-request", "--base:@=/cas/args/stack-sync", "--stage=sync",
		"--state:@=/cas/state", "--root:@=/cas/stack", "--result:@=/cas/empty",
		"--request-id=stack-sync-merge-"+salt()+"-"+strconv.Itoa(i))
	w.Caos("run-request-then", request, "--then:hash="+next(i))
}

func main() {
	w.Main(func() {
		if !w.Exists("/cas/args/stage") {
			base := commit(map[string]string{"a.txt": "one\ntwo\n"}, "base")
			trunk := commit(map[string]string{"a.txt": "one\ntwo\n", "trunk.txt": "trunk\n"}, "trunk", base)
			feature := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n"}, "feature", base)
			tests := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n", "tests.txt": "tests\n"}, "tests", feature)
			launch(0, base, trunk, []layer{
				{Name: "01-feature", Branch: "feature", Commit: feature, Remote: feature},
				{Name: "02-tests", Commit: tests},
			}, map[string]string{"trunk": trunk, "feature": feature, "tests": tests})
			return
		}
		var want map[string]string
		w.Must(json.Unmarshal([]byte(w.Read("/cas/args/want")), &want))
		const r = "/cas/args/result"
		w.Get(r)
		out := w.Read(r + "/stdout")
		fmt.Fprintf(os.Stderr, "%s", out)
		if strings.TrimSpace(w.Read("/cas/args/stage")) == "8" {
			// 02 is published but lacks a commit 01 gained since 02 was made: the
			// stack is bottom-heavy, so the sync refuses before it changes anything
			// (the trunk did not move, so there is nothing else for it to do).
			w.True(w.Exists(r+"/failed"), "the bottom-heavy stack was synced:\n%s", out)
			w.True(!w.Exists(r+"/root"), "a refused sync returned a root:\n%s", out)
			for _, phrase := range []string{"stack-sync refused; nothing changed", "02-tests does not contain 01-feature",
				"bottom-heavy", "caos-std/merge", `"root": "<stack>/02-tests"`, `"theirs": "<stack>/01-feature"`} {
				w.True(strings.Contains(out, phrase), "case 8 does not say %q:\n%s", phrase, out)
			}
			w.Report("stack-sync-merge: ALL PASS\n")
			return
		}
		w.True(!w.Exists(r+"/failed"), "the sync failed:\n%s", out)
		w.True(w.Exists(r+"/root"), "the sync returned no root:\n%s", out)
		w.Get(r + "/root")
		got := func(name string) string { return w.Caos("hash", r+"/root/"+name) }
		w.True(got("00-base") == want["trunk"], "00-base is %s, not the trunk's head:\n%s", got("00-base"), out)
		w.True(strings.Contains(w.Read(r+"/root/00-base.source.json"), want["trunk"]), "00-base.source.json does not name the new base")
		if want["gone"] == "" {
			w.True(w.Exists(r+"/root/01-feature.pr.md"), "the description was dropped")
		}
		switch stage := strings.TrimSpace(w.Read("/cas/args/stage")); stage {
		case "0":
			for _, phrase := range []string{"the trunk moved", "01-feature  feature: in sync, restacked onto 00-base",
				"02-tests  restacked onto 01-feature", "Next: run caos-std/stack-publish"} {
				w.True(strings.Contains(out, phrase), "case 0 does not say %q:\n%s", phrase, out)
			}
			f, t := files(got("01-feature")), files(got("02-tests"))
			w.True(keys(f) == "a.txt feature.txt trunk.txt", "01-feature after the restack holds %s", keys(f))
			w.True(keys(t) == "a.txt feature.txt tests.txt trunk.txt", "02-tests after the restack holds %s", keys(t))

			base := commit(map[string]string{"a.txt": "one\ntwo\n"}, "base 2")
			trunk := commit(map[string]string{"a.txt": "one\nTRUNK\n"}, "trunk 2", base)
			feature := commit(map[string]string{"a.txt": "one\nFEATURE\n"}, "feature 2", base)
			launch(1, base, trunk, []layer{{Name: "01-feature", Commit: feature}},
				map[string]string{"trunk": trunk, "feature": feature})
		case "1":
			for _, phrase := range []string{"the trunk moved", "FAILED: restacking 01-feature onto 00-base conflicts in a.txt",
				"caos-std/merge", `"root": "<stack>/01-feature"`, "The layers below it are synced"} {
				w.True(strings.Contains(out, phrase), "case 1 does not say %q:\n%s", phrase, out)
			}
			w.True(got("01-feature") == want["feature"], "the conflicting layer was changed")

			// 01's PR merged and the trunk holds its content (the squash), so it
			// is removed with its .pr.md, and the unpublished 02 above it is
			// restacked onto the new 00-base.
			base := commit(map[string]string{"a.txt": "one\ntwo\n"}, "base 3")
			feature := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n"}, "feature 3", base)
			tests := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n", "tests.txt": "tests\n"}, "tests 3", feature)
			trunk := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n", "trunk.txt": "trunk\n"}, "squash 3", base)
			launch(2, base, trunk, []layer{
				{Name: "01-feature", Branch: "feature", Commit: feature, Remote: feature, Merged: 7},
				{Name: "02-tests", Commit: tests},
			}, map[string]string{"trunk": trunk, "gone": "01-feature"})
		case "2":
			for _, phrase := range []string{"01-feature  PR #7 is merged, everything it holds is on main, removed with its .pr.md",
				"02-tests  restacked onto 00-base", "Next: run caos-std/stack-publish"} {
				w.True(strings.Contains(out, phrase), "case 2 does not say %q:\n%s", phrase, out)
			}
			w.True(!w.Exists(r+"/root/01-feature"), "the merged layer was not removed")
			w.True(!w.Exists(r+"/root/01-feature.pr.md"), "the merged layer's .pr.md was not removed")
			t := files(got("02-tests"))
			w.True(keys(t) == "a.txt feature.txt tests.txt trunk.txt", "02-tests after the removal holds %s", keys(t))

			// 01's PR merged, but the layer holds a commit of its own that the
			// trunk lacks: it is kept, flagged, and the sync does not say to publish.
			base := commit(map[string]string{"a.txt": "one\ntwo\n"}, "base 4")
			feature := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n"}, "feature 4", base)
			extra := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n", "extra.txt": "extra\n"}, "extra 4", feature)
			trunk := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n", "trunk.txt": "trunk\n"}, "squash 4", base)
			launch(3, base, trunk, []layer{
				{Name: "01-feature", Branch: "feature", Commit: extra, Remote: feature, Merged: 8},
			}, map[string]string{"trunk": trunk, "feature": extra})
		case "3":
			for _, phrase := range []string{"PR #8 is merged, but it holds changes that are not on main, so it is kept",
				"ATTENTION: the pull request of 01-feature is merged", "stack-publish refuses it"} {
				w.True(strings.Contains(out, phrase), "case 3 does not say %q:\n%s", phrase, out)
			}
			w.True(!strings.Contains(out, "Next: run caos-std/stack-publish"), "case 3 says to publish a merged layer:\n%s", out)
			f := files(got("01-feature"))
			w.True(keys(f) == "a.txt extra.txt feature.txt trunk.txt", "the kept layer holds %s", keys(f))

			// 01's PR merged and the trunk has since changed the same lines, so
			// merging the layer into the trunk conflicts; the layer has nothing of
			// its own beyond what it published, so it is still removed.
			base := commit(map[string]string{"a.txt": "one\ntwo\n"}, "base 5")
			feature := commit(map[string]string{"a.txt": "one\nFEATURE\n"}, "feature 5", base)
			trunk := commit(map[string]string{"a.txt": "one\nLATER\n"}, "trunk 5", base)
			launch(4, base, trunk, []layer{
				{Name: "01-feature", Branch: "feature", Commit: feature, Remote: feature, Merged: 9},
			}, map[string]string{"trunk": trunk, "gone": "01-feature"})
		case "4":
			says := "01-feature  PR #9 is merged, everything it holds is on main, removed with its .pr.md"
			w.True(strings.Contains(out, says), "case 4 does not say %q:\n%s", says, out)
			w.True(!w.Exists(r+"/root/01-feature"), "the merged layer was not removed")

			// A stack of two layers, both squash-merged one after the other, and
			// then the trunk changed the lines both touched. The squashes are
			// commits of their own, so neither layer is in the trunk's history,
			// and merging a layer into the trunk conflicts. Layer 2's published
			// head is GitHub's rebase of it onto the first squash, so its local
			// commits, and layer 1's, are on no remote branch either. What each
			// layer changes over the one below is what its squash commit changed.
			base := commit(map[string]string{"a.txt": "one\ntwo\nthree\n"}, "base 6")
			one := commit(map[string]string{"a.txt": "one\nL1\nthree\n"}, "layer 1", base)
			two := commit(map[string]string{"a.txt": "one\nL1\nL2\n"}, "layer 2", one)
			squash1 := commit(map[string]string{"a.txt": "one\nL1\nthree\n"}, "squash 1", base)
			squash2 := commit(map[string]string{"a.txt": "one\nL1\nL2\n"}, "squash 2", squash1)
			rebased := commit(map[string]string{"a.txt": "one\nL1\nL2\n"}, "layer 2 rebased", squash1)
			trunk := commit(map[string]string{"a.txt": "one\nL1 later\nL2 later\n"}, "trunk 6", squash2)
			launch(5, base, trunk, []layer{
				{Name: "01-feature", Branch: "feature", Commit: one, Remote: one, Merged: 11, MergeCommit: squash1},
				{Name: "02-tests", Branch: "tests", Commit: two, Remote: rebased, Merged: 12, MergeCommit: squash2},
			}, map[string]string{"trunk": trunk, "gone": "01-feature"})
		case "5":
			for _, says := range []string{
				"01-feature  PR #11 is merged, everything it holds is on main, removed with its .pr.md",
				"02-tests  PR #12 is merged, everything it holds is on main, removed with its .pr.md"} {
				w.True(strings.Contains(out, says), "case 5 does not say %q:\n%s", says, out)
			}
			w.True(!w.Exists(r+"/root/01-feature") && !w.Exists(r+"/root/02-tests"), "a squash-merged layer was not removed")

			// 01 and 02 were squash-merged, so the trunk holds their content in
			// commits that share no ancestry with them, and has moved on since. 03
			// adds one line next to the lines 01 and 02 changed. The last commit
			// the trunk and 03 share is the one BEFORE 01, so merging from there
			// has both sides changing the same lines and conflicts over content
			// that is identical. Replaying 03's own change, from 02 as it was,
			// is clean; the unpublished 04 above follows.
			base := commit(map[string]string{"a.txt": "one\ntwo\nthree\nfour\n"}, "base 7")
			one := commit(map[string]string{"a.txt": "one\nL1\nthree\nfour\n"}, "layer 1 of 7", base)
			two := commit(map[string]string{"a.txt": "one\nL1\nL2\nfour\n"}, "layer 2 of 7", one)
			top := commit(map[string]string{"a.txt": "one\nL1\nL2\nmine\nfour\n"}, "layer 3 of 7", two)
			more := commit(map[string]string{"a.txt": "one\nL1\nL2\nmine\nfour\n", "more.txt": "more\n"}, "layer 4 of 7", top)
			squash1 := commit(map[string]string{"a.txt": "one\nL1\nthree\nfour\n"}, "squash 1 of 7", base)
			squash2 := commit(map[string]string{"a.txt": "one\nL1\nL2\nfour\n"}, "squash 2 of 7", squash1)
			trunk := commit(map[string]string{"a.txt": "one\nL1\nL2\nfour\n", "trunk.txt": "trunk\n"}, "trunk 7", squash2)
			launch(6, base, trunk, []layer{
				{Name: "01-feature", Branch: "feature", Commit: one, Remote: one, Merged: 21, MergeCommit: squash1},
				{Name: "02-tests", Branch: "tests", Commit: two, Remote: two, Merged: 22, MergeCommit: squash2},
				{Name: "03-top", Branch: "top", Commit: top, Remote: top},
				{Name: "04-more", Commit: more},
			}, map[string]string{"trunk": trunk, "gone": "01-feature", "two": two})
		case "6":
			for _, says := range []string{
				"01-feature  PR #21 is merged, everything it holds is on main, removed with its .pr.md",
				"02-tests  PR #22 is merged, everything it holds is on main, removed with its .pr.md",
				"03-top  top: in sync, restacked onto 00-base by replaying its own change over 02-tests (" + want["two"][:12] + ")",
				"04-more  restacked onto 03-top", "Next: run caos-std/stack-publish"} {
				w.True(strings.Contains(out, says), "case 6 does not say %q:\n%s", says, out)
			}
			w.True(!strings.Contains(out, "FAILED"), "case 6 failed:\n%s", out)
			w.True(!w.Exists(r+"/root/01-feature") && !w.Exists(r+"/root/02-tests"), "a squash-merged layer was not removed")
			t, m := files(got("03-top")), files(got("04-more"))
			w.True(keys(t) == "a.txt trunk.txt", "03-top after the replay holds %s", keys(t))
			w.True(t["a.txt"] == "one\nL1\nL2\nmine\nfour\n", "03-top's a.txt after the replay is %q", t["a.txt"])
			w.True(keys(m) == "a.txt more.txt trunk.txt", "04-more after the replay holds %s", keys(m))
			w.True(m["a.txt"] == "one\nL1\nL2\nmine\nfour\n", "04-more's a.txt after the replay is %q", m["a.txt"])

			// The squash of 01 is not what 01 held: the line was edited before the
			// PR merged. 02 changes that same line, so replaying 02's own change
			// onto the trunk is a real conflict. The sync stops there, says the
			// restack was a replay, and names the merge to run with its merge-base.
			base := commit(map[string]string{"a.txt": "one\ntwo\nthree\n"}, "base 8")
			one := commit(map[string]string{"a.txt": "one\nL1\nthree\n"}, "layer 1 of 8", base)
			two := commit(map[string]string{"a.txt": "one\nL1 mine\nthree\n"}, "layer 2 of 8", one)
			trunk := commit(map[string]string{"a.txt": "one\nL1 edited\nthree\n"}, "squash 8", base)
			launch(7, base, trunk, []layer{
				{Name: "01-feature", Branch: "feature", Commit: one, Remote: one, Merged: 23, MergeCommit: trunk},
				{Name: "02-tests", Branch: "tests", Commit: two, Remote: two},
			}, map[string]string{"trunk": trunk, "gone": "01-feature", "one": one, "two": two})
		case "7":
			for _, says := range []string{
				"01-feature  PR #23 is merged, everything it holds is on main, removed with its .pr.md",
				"FAILED: restacking 02-tests onto 00-base conflicts in a.txt",
				"a replay of the layer's own change", "01-feature as it was before this sync (" + want["one"][:12] + ")",
				"caos-std/merge", `"root": "<stack>/02-tests"`, `"theirs": "` + want["trunk"] + `"`,
				`"merge-base": "` + want["one"] + `"`, "The layers below it are synced"} {
				w.True(strings.Contains(out, says), "case 7 does not say %q:\n%s", says, out)
			}
			w.True(!w.Exists(r+"/root/01-feature"), "the merged layer was not removed")
			w.True(got("02-tests") == want["two"], "the conflicting layer was changed")

			// A bottom-heavy stack: 01 gained a commit after 02 was made on it, so
			// 02 does not contain 01. The sync refuses it rather than merging 01
			// into 02 on its own.
			base := commit(map[string]string{"a.txt": "one\ntwo\n"}, "base 7")
			feature := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n"}, "feature 7", base)
			tests := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature\n", "tests.txt": "tests\n"}, "tests 7", feature)
			later := commit(map[string]string{"a.txt": "one\ntwo\n", "feature.txt": "feature 2\n"}, "feature again 7", feature)
			launch(6, base, base, []layer{
				{Name: "01-feature", Branch: "feature", Commit: later, Remote: later},
				{Name: "02-tests", Branch: "tests", Commit: tests, Remote: tests},
			}, map[string]string{"trunk": base})
		default:
			w.True(false, "unknown stage %q", stage)
		}
	})
}
