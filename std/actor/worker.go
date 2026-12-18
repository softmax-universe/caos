// The actor wrapper (README.md): run an inner `(state, message) ->
// (state', reply)` request against state kept on a Git branch, and publish the
// new state with a compare-and-swap.
//
// `Q = actor { state-ref, inner, request-id, message }` has two positions:
//
//   - start reads the branch head (`caos ref-get`), takes the `state/` subtree
//     oid from the head's tree, builds the inner request and tail-calls it with
//     Q (plus the observed head and the input state) as the callback;
//   - finish receives the inner's `{state, reply}`. An unchanged state returns
//     the reply without touching the branch; otherwise it mints
//     `{state: <new oid>}` as a commit on the observed head with
//     `caos put-commit` and moves the branch with a compare-and-swap. After
//     a lost race it starts the message again on the head as it is now (the
//     message is idempotent), up to `--attempts` times (8 unless given); a
//     message that loses them all fails the request, which is never cached.
//
// Neither position checks the state out: it travels as a tree oid.
//
// THIS IS A RESIDENT WORKER (design/daemons.md). A request that names the
// actor as its `affinity` (the same text as `state-ref`) is answered by one
// process per actor, which stays between jobs: start, finish and the next
// message's start are jobs of one process, with no container to start and no
// program to compile. A request with no `affinity` gets a process of its own,
// as before. The program is compiled (std/go-build) and baked into its image
// (std/image-with-worker), because a resident image must not run a program its
// caller binds. Whether the INNER is resident is the caller's choice: it is in
// the `inner` template, as an `affinity` curried onto a resident image, or not.
//
// WHAT IS KEPT BETWEEN JOBS is one thing that cannot go stale: which state a
// head commit holds. The head itself is read from the server on every start,
// because the branch is the truth and anyone may move it; and the mailbox
// orders JOBS, not messages (another message's start can run between this
// one's start and its finish), so the compare-and-swap stays. The message
// that loses is applied again by this wrapper, not by its caller.
//
// THE BRANCH IS READ AND MOVED WITH `caos ref-get` AND `caos ref-set`, not with
// git, and there is no git in this image. `ref-set --expected=<observed head>`
// is a compare-and-swap the server checks under the ref's lock, and the new
// commit is already on the server (`caos put-commit` put it there), so nothing
// is pushed: no scratch repository, no fetch of the parent, no history. The
// head's state is read the same way: the commit names its tree, and the tree's
// `state` entry is listed, not fetched. tests/actor-ref still proves the
// receive-pack route works for git clients.
package main

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"

	"caos/w"
)

const (
	stateEntry = "state"
	noHead     = "none"
	absent     = "absent"
	// defaultAttempts bounds a message that keeps losing. Each lost race means
	// another writer published, so eight is seven other updates overtaking
	// one message between its start and its finish.
	defaultAttempts = 8
)

// states is the `state/` subtree oid of each head commit this process has
// read or published ("" for a head with no state entry). A commit's content
// never changes, so this is safe to keep for the life of the process.
var states = map[string]string{}

// job is which of this process's jobs is running. /cas outlives a job in a
// resident process and a CAS path is recorded once, so every scratch path
// under /cas carries it (`at`).
var job int

func at(name string) string { return fmt.Sprintf("/cas/actor-%s-%d", name, job) }

// readArg fetches a blob argument and returns it trimmed.
func readArg(name string) string {
	return strings.TrimSpace(w.Read("/cas/args/" + name))
}

// readRef is the branch's head on the server, or "" if the branch is absent
// (`caos ref-get` exits 2 and writes nothing). `caos ref-get` records the head
// at the CAS path `path`. Any other failure ends the request.
func readRef(ref, path string) string {
	cmd := exec.Command("caos", "ref-get", ref, path)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	err := cmd.Run()
	if exit, ok := err.(*exec.ExitError); ok && exit.ExitCode() == 2 {
		return ""
	}
	w.True(err == nil, "caos ref-get %s %s: %v: %s", ref, path, err, strings.TrimSpace(stderr.String()))
	return w.Hash(path)
}

// stateOf is the `state/` subtree oid of the head recorded at headPath, or ""
// if its tree has none. It reads the commit object and lists its root tree;
// nothing under the tree is fetched.
func stateOf(head, headPath string) string {
	if oid, known := states[head]; known {
		return oid
	}
	// The ref's value is the raw commit object; its first line names the tree.
	first, _, _ := strings.Cut(w.Read(headPath), "\n")
	tree, isTree := strings.CutPrefix(first, "tree ")
	w.True(isTree, "the commit %s names no tree", head)
	root := at("root")
	w.Caos("get-hash", tree, root)
	w.Get(root)
	oid := ""
	if w.Exists(filepath.Join(root, stateEntry)) {
		oid = w.Hash(filepath.Join(root, stateEntry))
	}
	states[head] = oid
	return oid
}

// emptyState is the empty tree, as a CAS path (so it can be bound by path).
func emptyState() string {
	dir := "/tmp/actor-empty-state"
	w.Must(os.RemoveAll(dir))
	w.Must(os.MkdirAll(dir, 0o755))
	w.Put(dir, at("empty-state"))
	return at("empty-state")
}

func main() {
	w.Serve(func(n int) {
		job = n
		stateRef := readArg("state-ref")
		w.True(strings.HasPrefix(stateRef, "refs/heads/actors/") && !strings.Contains(stateRef, ".."),
			"state-ref %q must be under refs/heads/actors/", stateRef)
		// The server hands every job that names an `affinity` to the process
		// that owns it. One process is one actor: a caller cannot queue behind
		// another actor's messages, or have this one answer for it.
		if w.Exists("/cas/args/affinity") {
			affinity := readArg("affinity")
			w.True(affinity == stateRef, "--affinity is %q, not this actor's state-ref %q", affinity, stateRef)
		}
		if w.Exists("/cas/args/result") {
			finish(stateRef)
		} else {
			// Q itself is the origin every callback of this message is built on.
			start(stateRef, w.Hash("/cas/args"), 1)
		}
	})
}

// attempts is how many times one message may be applied before a lost race
// fails the request: --attempts, or defaultAttempts.
func attempts() int {
	if !w.Exists("/cas/args/attempts") {
		return defaultAttempts
	}
	text := readArg("attempts")
	n, err := strconv.Atoi(text)
	w.True(err == nil && n >= 1, "--attempts is %q, not a count of at least 1", text)
	return n
}

// start applies the message to the branch's head as it is now. origin is the
// hash of the request as the caller sent it and attempt counts from 1; a
// second attempt is started by finish, after a lost race.
func start(stateRef, origin string, attempt int) {
	head := readRef(stateRef, at("head"))
	statePath, stateOid := "", ""
	if head != "" {
		stateOid = stateOf(head, at("head"))
	}
	if stateOid != "" {
		statePath = at("state")
		w.Caos("get-hash", stateOid, statePath)
	} else {
		statePath = emptyState()
		stateOid = w.Hash(statePath)
	}

	request := w.Caos("prepare-request", "--base:@=/cas/args/inner",
		"--state:@="+statePath, "--message:@=/cas/args/message")

	// The callback is the caller's Q, carrying what finish needs to publish,
	// and Q itself so that finish can start the message again. It keeps Q's
	// `affinity`, so finish is a job of the process that ran start.
	headText := head
	if headText == "" {
		headText = noHead
	}
	callback := w.Caos("curry", "--base:hash="+origin, "--origin:hash="+origin,
		"--head="+headText, "--old-state="+stateOid, "--attempt="+strconv.Itoa(attempt))
	w.Caos("run-request-then", request, "--then:hash="+callback)
}

func finish(stateRef string) {
	result := "/cas/args/result"
	// List the result's children as hash-tagged entries; nothing is downloaded.
	w.Get(result)
	newState := w.Hash(filepath.Join(result, stateEntry))
	if newState != readArg("old-state") {
		head := readArg("head")
		if head == noHead {
			head = ""
		}
		if !publish(stateRef, head, newState) {
			// Lost the race: another writer moved the branch between this
			// message's start and now. The message is idempotent, so apply
			// it again to the head as it is now, as a new attempt.
			attempt := w.Check(strconv.Atoi(readArg("attempt")))
			w.True(attempt < attempts(), "lost the race for %s %d times", stateRef, attempt)
			start(stateRef, w.Hash("/cas/args/origin"), attempt+1)
			return
		}
	}
	w.Caos("forward", filepath.Join(result, "reply"), "/cas/out")
}

// publish mints the commit {state: newState} on head and moves the branch. It
// reports false if the branch was moved by someone else first (a lost race),
// and fails the request if the branch could not be moved for another reason.
func publish(stateRef, head, newState string) bool {
	// The root tree {state: <newState>}: a symlink to the already-fetched
	// result entry, which `caos put` resolves to its recorded hash.
	root := "/tmp/actor-root"
	w.Must(os.RemoveAll(root))
	w.Must(os.MkdirAll(root, 0o755))
	w.Must(os.Symlink("/cas/args/result/"+stateEntry, filepath.Join(root, stateEntry)))
	w.Put(root, at("new-root"))
	tree := w.Hash(at("new-root"))

	text := "tree " + tree + "\n"
	if head != "" {
		text += "parent " + head + "\n"
	}
	text += "author actor <actor@caos> 0 +0000\ncommitter actor <actor@caos> 0 +0000\n\nactor state\n"
	w.Must(os.WriteFile("/tmp/actor-commit", []byte(text), 0o644))
	candidate := w.Caos("put-commit", "/tmp/actor-commit", at("new-commit"))

	old := head
	if old == "" {
		old = absent
	}
	complaint, err := setRef(stateRef, old, at("new-commit"))
	if err != nil {
		// Ambiguous or refused: re-read the ref to learn what actually happened.
		switch observed := readRef(stateRef, at("observed-head")); {
		case observed == candidate:
		case observed == head:
			w.True(false, "moving %s: %v: %s", stateRef, err, complaint)
		default:
			return false
		}
	}
	states[candidate] = newState
	return true
}

// setRef moves ref from old to the commit recorded at the CAS path newPath
// with a compare-and-swap, returning the server's complaint rather than
// failing: a refusal (a stale old value) and an ambiguous outcome (the reply
// lost) are told apart by re-reading the ref.
func setRef(ref, old, newPath string) (string, error) {
	cmd := exec.Command("caos", "ref-set", ref, "--new:@="+newPath, "--expected="+old)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	err := cmd.Run()
	return strings.TrimSpace(stderr.String()), err
}
