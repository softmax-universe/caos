// The merge worker (SPEC "Merging and conflict resolution"): three-way merge
// a commit into a source tree.
//
//	root       (:commit=)  the source tree commit to merge into (the current
//	                       side): the tool declares `@root`, and the root is a
//	                       source tree (design/tool-contract.md)
//	theirs     (:commit=)  the commit to merge in
//	merge-base (:commit=)  optional: the merge base to use instead of the one
//	                       git finds, e.g. the old tip of the layer below when
//	                       rebuilding a stack on a force-pushed base
//
// The result is one commit M = (merged tree, parents [ours, theirs]). On a
// conflict the merged tree carries git's inline markers PLUS a reserved
// .caos/conflicts file: git's own unmerged notation, which text markers cannot
// express for structural conflicts (see SPEC).
//
// GIT DOES THE MERGE, which is the whole reason this worker runs on an image
// that has it (std/git-runtime): `git merge-tree --write-tree` is index-free
// and worktree-free, and reproducing its conflict notation is not worth it.
// The program is compiled (std/go-build) and baked onto that image
// (std/image-with-worker). It was a bash script in a flake image of its own,
// from when a compiled worker could not be given git.
package main

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"caos/w"
)

const (
	repo = "/tmp/merge-repo"
	work = "/tmp/merge-work"
	res  = "/tmp/merge-result"
)

// conflictsIntro is the head of the reply to a merge that conflicted.
const conflictsIntro = `merge produced conflicts. The source tree now carries git's inline conflict
markers in the affected files, plus .caos/conflicts (git's unmerged notation,
richer than markers). Resolve each path -- edit the file, reading a stage's
content with ` + "`read`" + ` (pass the stage oid as ` + "`root`" + `) -- then delete that path's
rows from .caos/conflicts. Saving the resolution removes the empty ledger and
its .caos directory if empty. Bash edits and deletions are committed
automatically. Run relevant checks.

.caos/conflicts:
`

// answer publishes the writer result `{stdout, root}` (design/tool-contract.md)
// and, for a refusal, `failed`. root is "" or the CAS path of the new commit.
func answer(stdout, root, failed string) {
	w.Must(os.RemoveAll(res))
	w.Must(os.MkdirAll(res, 0o755))
	w.Must(os.WriteFile(filepath.Join(res, "stdout"), []byte(stdout), 0o644))
	if failed != "" {
		w.Must(os.WriteFile(filepath.Join(res, "failed"), []byte(failed), 0o644))
	}
	if root != "" {
		w.Must(os.Symlink(root, filepath.Join(res, "root")))
	}
	w.Put(res, "/cas/out")
}

// refuse answers with a reason the model can act on, and `failed`.
func refuse(reason string) {
	answer("merge: "+reason+"\n", "", "merge refused\n")
}

// git runs git in the scratch repository and returns its stdout, untrimmed,
// and its exit status. Stderr goes to the job's log.
func git(env []string, args ...string) (string, int) {
	cmd := exec.Command("git", append([]string{"-C", repo}, args...)...)
	cmd.Env = append(os.Environ(), env...)
	var out bytes.Buffer
	cmd.Stdout, cmd.Stderr = &out, os.Stderr
	err := cmd.Run()
	code := 0
	if exit, ok := err.(*exec.ExitError); ok {
		code = exit.ExitCode()
	} else if err != nil {
		w.True(false, "git %v: %v", args, err)
	}
	return out.String(), code
}

func mustGit(args ...string) string {
	out, code := git(nil, args...)
	w.True(code == 0, "git %v: exit %d", args, code)
	return strings.TrimSpace(out)
}

func main() {
	w.Main(func() {
		if !w.Exists("/cas/args/root") {
			refuse("nothing is at the root path: root is the source tree to merge into, such as sources/<repo>/02-layer")
			return
		}
		if w.Caos("kind", "/cas/args/root") != "commit" {
			refuse("the root is not a source tree: merge advances a source tree (a code reference), such as sources/<repo>/02-layer")
			return
		}

		// The commit args are recorded ids; the objects come from the server
		// over git below, so nothing is fetched through caos.
		ours, theirs := w.Hash("/cas/args/root"), w.Hash("/cas/args/theirs")
		commits := []string{ours, theirs}
		mergeArgs := []string{"merge-tree", "--write-tree"}
		if w.Exists("/cas/args/merge-base") {
			base := w.Hash("/cas/args/merge-base")
			commits = append(commits, base)
			mergeArgs = append(mergeArgs, "--merge-base="+base)
		}

		// A throwaway repository holding the commit GRAPH ONLY (`tree:0`):
		// every ancestor commit, which merge-base needs, and none of the
		// history's trees or blobs. origin is a promisor remote, so merge-tree
		// faults in exactly the three trees it merges and the blobs that
		// differ. A bare-hash filtered fetch works because the server sets
		// uploadpack.allowAnySHA1InWant and uploadpack.allowFilter.
		w.Must(os.RemoveAll(repo))
		w.Must(os.MkdirAll(repo, 0o755))
		mustGit("init", "-q")
		mustGit("remote", "add", "origin", os.Getenv("CAOS_SERVER_URL"))
		mustGit("config", "extensions.partialClone", "origin")
		mustGit("config", "remote.origin.promisor", "true")
		mustGit("config", "remote.origin.partialclonefilter", "tree:0")
		mustGit(append([]string{"fetch", "-q", "--filter=tree:0", "origin"}, commits...)...)
		when := mustGit("show", "-s", "--format=%ct", ours)

		// merge-tree writes the merged tree to the object store and prints its
		// oid on line 1. On a conflict it exits 1 and prints, after the oid,
		// the unmerged-file notation and its informational messages. Any other
		// exit is a real failure.
		out, code := git(nil, append(mergeArgs, ours, theirs)...)
		w.True(code == 0 || code == 1, "git merge-tree failed (exit %d): %s", code, out)
		merged, notation, _ := strings.Cut(strings.TrimRight(out, "\n"), "\n")

		export(merged)
		conflicts := ""
		if code == 1 {
			// The authoritative conflict set, verbatim. The agent resolves a
			// path by editing it and deleting its rows here (SPEC).
			conflicts = notation + "\n"
			w.Must(os.MkdirAll(filepath.Join(work, ".caos"), 0o755))
			w.Must(os.WriteFile(filepath.Join(work, ".caos", "conflicts"), []byte(conflicts), 0o644))
		}
		w.Put(work, "/cas/merged")

		// M = (merged tree, parents [ours, theirs]). Inheriting ours' time
		// keeps a merge of the same two commits a pure value while giving
		// session merges a useful date.
		body := fmt.Sprintf("tree %s\nparent %s\nparent %s\nauthor caos <caos@caos> %s +0000\ncommitter caos <caos@caos> %s +0000\n\nmerge %s into %s\n",
			w.Hash("/cas/merged"), ours, theirs, when, when, theirs, ours)
		w.Must(os.WriteFile("/tmp/merge-commit", []byte(body), 0o644))
		w.Caos("put-commit", "/tmp/merge-commit", "/cas/mergecommit")

		// `root` is the COMMIT rather than a tree, because a merge needs a
		// second parent: every other writer of a source tree hands back a tree
		// and lets the harness commit it. A conflict is NOT a failed call: the
		// proposal is wanted and the model is being asked to finish it.
		if code == 1 {
			answer(conflictsIntro+conflicts, "/cas/mergecommit", "")
		} else {
			answer("merge completed cleanly; the source tree is the merged result.\n", "/cas/mergecommit", "")
		}
	})
}

// export checks the merged tree out into `work` for caos to ingest:
// `read-tree -u` fetches the blobs it lacks from the server in one go and
// keeps modes and symlinks. A gitlink checks out as an empty directory, so
// each is replaced by its commit (as std/stack-sync does).
func export(tree string) {
	w.Must(os.RemoveAll(work))
	w.Must(os.MkdirAll(work, 0o755))
	w.Must(os.RemoveAll("/tmp/merge-index"))
	_, code := git([]string{"GIT_INDEX_FILE=/tmp/merge-index"}, "--work-tree="+work, "read-tree", "-m", "-u", tree)
	w.True(code == 0, "git read-tree -u %s: exit %d", tree, code)
	for _, entry := range strings.Split(mustGit("ls-tree", "-r", "-z", tree), "\x00") {
		meta, path, ok := strings.Cut(entry, "\t")
		fields := strings.Fields(meta)
		if !ok || len(fields) != 3 || fields[0] != "160000" {
			continue
		}
		at := "/cas/merge-gitlink-" + fields[2]
		if !w.Exists(at) {
			w.Caos("get-hash", fields[2], at)
		}
		w.Must(os.RemoveAll(filepath.Join(work, path)))
		w.Must(os.MkdirAll(filepath.Dir(filepath.Join(work, path)), 0o755))
		w.Must(os.Symlink(at, filepath.Join(work, path)))
	}
}
