// tests/flake-update — a WORKER test: no client, no repo.
//
// Runs std/flake-update twice over ./flake, a fixture whose one input is
// github:nix-systems/default (a tiny repo with no inputs of its own).
//
// Covers: locking from flake.nix alone (nix fetches the tip, and the lock names
// a commit and a narHash); pinning one input to a commit through its `original`
// (the lock then carries exactly that commit, the narHash nix computes for it is
// the one every flake.lock pinning that commit carries, and the original is
// still what flake.nix says); the result being the lock alone; and a user error
// (`rev` without `input`) answered as `{stdout, failed}` rather than a crash.
//
// Staged: a run cannot be waited on, so each assertion is the `then` of the run
// it is about.
package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"strings"

	"caos/w"
)

// The lock entry every flake pinning this commit of nix-systems/default carries.
const (
	pin    = "da67096a3b9bf56a91d16901293e51ba5b49a27e"
	pinNar = "sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768="
)

// next is this test curried for a stage, the `then` of a run. EVERYTHING A
// LATER STAGE READS IS FORWARDED: `base` is the reserved base entry, not this
// job's ArgTree.
func next(stage string) string {
	return w.Caos("curry", "--base:@=/cas/args/base", "--worker1:@=/cas/args/worker1",
		"--stage="+stage, "--test-salt:@=/cas/args/test-salt",
		"--update:@=/cas/args/update", "--flake:@=/cas/args/flake")
}

// result is the run's result, whose stdout must be the lock alone: JSON
// (the root contract's answer, design/tool-contract.md).
func result() (raw []byte, lock map[string]any) {
	const r = "/cas/args/result"
	w.Get(r)
	w.True(w.Check(os.Lstat(r)).IsDir(), "the result is not a tree")
	w.True(!w.Exists(r+"/failed"), "the update failed: %s", w.Read(r+"/stdout"))
	raw = []byte(w.Read(r + "/stdout"))
	w.Must(json.Unmarshal(raw, &lock))
	return raw, lock
}

// update runs std/flake-update over the tree at `root`, with `args`, and
// checks it in stage `then`.
func update(root, then string, args ...string) {
	request := w.Caos(append([]string{"prepare-request", "--base:@=/cas/args/update", "--root:@=" + root}, args...)...)
	w.Caos("run-request-then", request, "--then:hash="+next(then))
}

// systems is the fixture input's node in a lock.
func systems(lock map[string]any) map[string]any {
	return lock["nodes"].(map[string]any)["systems"].(map[string]any)
}

func main() {
	w.Main(func() {
		stage := ""
		if w.Exists("/cas/args/stage") {
			stage = strings.TrimSpace(w.Read("/cas/args/stage"))
		}
		switch stage {
		case "":
			w.Step("lock from flake.nix alone")
			update("/cas/args/flake", "locked")

		case "locked":
			raw, lock := result()
			locked := systems(lock)["locked"].(map[string]any)
			rev, _ := locked["rev"].(string)
			nar, _ := locked["narHash"].(string)
			w.True(locked["type"] == "github" && len(rev) == 40 && strings.HasPrefix(nar, "sha256-"),
				"the lock does not pin systems to a github commit: %s", raw)
			w.Step("ok: systems locked at " + rev)

			w.Step("pin one input to a commit")
			const dir = "/tmp/flake2"
			w.Must(os.MkdirAll(dir, 0o755))
			w.Get("/cas/args/flake")
			w.Must(os.WriteFile(filepath.Join(dir, "flake.nix"), []byte(w.Read("/cas/args/flake/flake.nix")), 0o644))
			w.Must(os.WriteFile(filepath.Join(dir, "flake.lock"), raw, 0o644))
			w.Put(dir, "/cas/flake2")
			update("/cas/flake2", "pinned", "--input=systems", "--rev="+pin)

		case "pinned":
			_, lock := result()
			node := systems(lock)
			locked := node["locked"].(map[string]any)
			w.True(locked["rev"] == pin, "systems pinned to %v, not %s", locked["rev"], pin)
			w.True(locked["narHash"] == pinNar, "narHash for %s is %v, expected %s", pin, locked["narHash"], pinNar)
			want := map[string]any{"owner": "nix-systems", "repo": "default", "type": "github"}
			w.True(reflect.DeepEqual(node["original"], want), "original changed: %v", node["original"])
			w.Step("ok: pinned, narHash agrees, original kept")

			// A user error is ANSWERED, `{stdout, failed}`, not a crashed run:
			// `rev` without `input` is refused before nix is ever asked.
			w.Step("a user error is a refusal")
			update("/cas/args/flake", "refused", "--rev="+pin)

		case "refused":
			const r = "/cas/args/result"
			w.Get(r)
			w.True(w.Check(os.Lstat(r)).IsDir(), "the refusal is not a result tree")
			w.True(w.Exists(r+"/failed"), "rev without input was not refused: %s", w.Read(r+"/stdout"))
			why := w.Read(r + "/stdout")
			w.True(strings.Contains(why, "rev needs input"), "the refusal does not say why: %q", why)
			w.Step("ok: refused with {stdout, failed}")
			w.Report("flake-update: ALL PASS\n")

		default:
			w.True(false, "unknown --stage: %s", stage)
		}
	})
}
