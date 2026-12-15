package w

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"strings"
)

// The caos worker CLI, as a worker script wants it. Every Go worker was
// defining these for itself (std/actor, tests/*, anything curried onto std/go),
// each a little differently.

// Caos runs `caos <args>` and returns its trimmed stdout. Stderr is kept apart —
// a printed hash must not be mixed with a warning — and becomes the diagnostic
// when the command fails.
func Caos(args ...string) string {
	cmd := exec.Command("caos", args...)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		panic(failed{fmt.Sprintf("caos %s: %v: %s", strings.Join(args, " "), err, strings.TrimSpace(stderr.String()))})
	}
	return strings.TrimSpace(string(out))
}

// Get fetches the placeholder at path. For a tree that is ONE level: its
// entries appear, as placeholders (a directory for a subtree, a file for a
// blob) or, for a git symlink, as the real link. Nothing below is read.
func Get(path string) { Caos("get", path) }

// GetAll fetches path and everything under it. Prefer Get: it is the whole
// tree that this exists to avoid loading.
func GetAll(path string) { Caos("get", "-r", path) }

// Read fetches the blob at path and returns its content.
func Read(path string) string {
	Get(path)
	return string(Check(os.ReadFile(path)))
}

// Put records the file or directory src at the CAS path dst. A symlink inside
// src that points at an already-fetched CAS entry is stored as that entry, by
// its recorded hash, without being read.
func Put(src, dst string) { Caos("put", src, dst) }

// Hash is the git object id recorded on a CAS path.
func Hash(path string) string { return Caos("hash", path) }

// Serve is Main for a worker that may be RESIDENT (design/daemons.md): it runs
// job for this job and then, where the image allows it and the job is keyed,
// asks for the next one with `caos next` and runs job again in the same
// process, until the runner says to leave. n counts this process's jobs from
// 1: a CAS path is recorded once and /cas outlives a job here, so a job names
// its scratch paths with it.
//
// Anywhere else it is Main: one job, and a failure exits 1. A resident job
// that fails is reported with `caos next --error`, which fails that job alone,
// and the process stays; so job must leave nothing behind that a later job
// would trust. What may be kept between jobs is what cannot go stale: content,
// by its hash.
//
// A worker built for this is compiled (std/go-build) and baked into a
// resident image (std/image-with-worker): a resident image must not run a
// program its caller binds.
func Serve(job func(n int)) {
	for n := 1; ; n++ {
		// Whether this job is one of a process that stays. Read now: `caos
		// next` replaces /cas/args with the next job's.
		stays := os.Getenv("CAOS_RESIDENT") == "1" && Exists("/cas/args/affinity")
		if stays {
			// Which of this process's jobs this is, as a node of the job's
			// trace: what shows that a job was answered by a process that had
			// stayed. Best effort, like every trace write.
			_ = exec.Command("caos", "trace-phase", fmt.Sprintf("job %d", n)).Run()
		}
		msg, ok := attempt(func() { job(n) })
		if !ok {
			fmt.Fprintln(os.Stderr, "FAIL: "+msg)
		}
		if !stays {
			if !ok {
				os.Exit(1)
			}
			return
		}
		_ = exec.Command("caos", "trace-phase").Run()
		args := []string{"next"}
		if !ok {
			args = append(args, "--error", msg)
		}
		cmd := exec.Command("caos", args...)
		cmd.Stderr = os.Stderr
		err := cmd.Run()
		if err == nil {
			continue
		}
		// 10: leave. The last result is already posted.
		if exit, isExit := err.(*exec.ExitError); isExit && exit.ExitCode() == 10 {
			return
		}
		fmt.Fprintf(os.Stderr, "FAIL: caos next: %v\n", err)
		os.Exit(1)
	}
}

// attempt runs body and reports whether it failed by this package's policy
// (True, Must, Check, Caos, ...), with the message. Any other panic is a bug
// and is not caught.
func attempt(body func()) (msg string, ok bool) {
	defer func() {
		r := recover()
		if r == nil {
			return
		}
		f, isFailed := r.(failed)
		if !isFailed {
			panic(r)
		}
		msg, ok = f.msg, false
	}()
	body()
	return "", true
}

// Exists reports whether path is present, without following a symlink.
func Exists(path string) bool {
	_, err := os.Lstat(path)
	return err == nil
}
