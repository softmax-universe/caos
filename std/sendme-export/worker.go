// std/sendme-export: serve a caos object (a blob or a tree) over iroh with
// `sendme send`, for `sendme receive <ticket>` on another machine. The
// reverse of std/sendme-import.
//
//	object   the hash (40 hex) of the blob or tree to send
//	affinity the same hash: it keys the process that serves the object
//	name     the file or directory name the receiver gets (default `export`)
//	minutes  how long to serve (default 10)
//	archive  for a tree: `true` (default) sends <name>.tar, `false` the loose
//	         files. sendme does not carry file modes, so loose executables
//	         arrive without their x bit.
//	nonce    anything; change it to serve the same object again
//
// RESIDENT (design/daemons.md). A job is keyed by (base, affinity), and the
// caller's affinity must be the object's hash, so each object has a process
// of its own and no export waits behind another object's. A job starts a
// sendme, reports its ticket, and w.Serve's `caos next` posts that result AT
// ONCE while the process stays up serving. Another job for the same object
// (a new nonce, a new name) is handled by the same process, beside the first,
// and each sendme runs under its own `timeout`, so every export stops at its
// own deadline. The process stays until the runner tells it to leave
// (eviction, or the image's lifetime cap): see `stays` below.
//
// A result is cached like any run: the same arguments return the old ticket
// without serving. That is what `nonce` is for.
//
// Off a resident image, w.Serve returns after the one job and
// this serves in place until the time is up: the caller then waits that long
// for its ticket, but the ticket still works.
package main

import (
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"

	"caos/w"
)

var (
	hexHash   = regexp.MustCompile(`^[0-9a-f]{40}$`)
	plainName = regexp.MustCompile(`^[A-Za-z0-9._-]+$`)
	ticketRe  = regexp.MustCompile(`blob[a-z0-9]{40,}`)
)

// The sendmes this process is serving, and whether it stays between jobs.
//
// A resident process does NOT leave when its last export stops. It stays in
// `caos next` until the runner tells it to leave (eviction, or the image's
// lifetime cap), as caos' other resident workers do. Leaving on its own from
// inside `caos next` was tried, and a later job for the same object then
// hung, never dispatched. Off a resident image there is no `caos next`, so the
// one job's process serves in place until its export stops (`done`).
var (
	mu      sync.Mutex
	serving int
	stays   bool
	done    = make(chan struct{})
)

func main() {
	stays = os.Getenv("CAOS_RESIDENT") == "1" && w.Exists("/cas/args/affinity")
	w.Serve(job)
	if !stays {
		fmt.Fprintln(os.Stderr, "sendme-export: not resident here; serving in place")
		<-done
	}
}

func arg(name, def string) string {
	path := "/cas/args/" + name
	if !w.Exists(path) {
		return def
	}
	return strings.TrimSpace(w.Read(path))
}

func job(n int) {
	obj := arg("object", "")
	name := arg("name", "export")
	minutesArg := arg("minutes", "10")
	archive := arg("archive", "true")
	w.True(hexHash.MatchString(obj), "object must be a 40-hex caos hash, got %q", obj)
	affinity := arg("affinity", "")
	w.True(affinity == obj, "affinity must be the object's hash, %s, got %q: it names the process that serves the object", obj, affinity)
	w.True(plainName.MatchString(name), "name must be a plain file name, got %q", name)
	minutes, err := strconv.Atoi(minutesArg)
	// At most the image's lifetime cap (std/sendme-runtime), which ends the
	// process and every export it serves.
	w.True(err == nil && minutes >= 1 && minutes <= 240, "minutes must be a whole number from 1 to 240, got %q", minutesArg)
	w.True(archive == "true" || archive == "false", "archive must be true or false, got %q", archive)

	// A fresh /cas path per job: in a resident process an earlier job's is
	// still there, and a /cas entry is not replaced.
	cas := fmt.Sprintf("/cas/obj-%d", n)
	w.Caos("get-hash", obj, cas)
	w.GetAll(cas)
	dir := fmt.Sprintf("/tmp/send/%d", n)
	w.Must(os.MkdirAll(dir, 0o755))
	run("cp", "-rL", cas, filepath.Join(dir, name))
	run("chmod", "-R", "u+rwX", filepath.Join(dir, name))

	send, note := name, ""
	if info := w.Check(os.Stat(filepath.Join(dir, name))); info.IsDir() && archive == "true" {
		send = name + ".tar"
		run("tar", "-C", dir, "-cf", filepath.Join(dir, send), name)
		note = fmt.Sprintf("# %d executable file(s) in %s\n", executables(filepath.Join(dir, name)), send)
	}

	// Under a pseudo-terminal (script): without one, `sendme send` panics a
	// few seconds in. Each export has its OWN deadline: `timeout` ends this
	// sendme when its minutes are up, whatever else the process serves.
	logPath := filepath.Join(dir, "sendme.log")
	log := w.Check(os.Create(logPath))
	cmd := exec.Command("timeout", fmt.Sprintf("%dm", minutes),
		"script", "-qefc", "sendme send '"+send+"'", "/dev/null")
	cmd.Dir = dir
	cmd.Env = append(os.Environ(), "RUST_LOG=iroh=warn", "NO_COLOR=1")
	cmd.Stdout, cmd.Stderr = log, log
	w.Must(cmd.Start())
	exited := make(chan struct{})
	go func() { _ = cmd.Wait(); log.Close(); close(exited) }()

	ticket := ""
	for deadline := time.Now().Add(2 * time.Minute); ticket == ""; {
		ticket = ticketRe.FindString(string(w.Check(os.ReadFile(logPath))))
		if ticket != "" {
			break
		}
		select {
		case <-exited:
			w.True(false, "sendme exited before printing a ticket: %s", w.Check(os.ReadFile(logPath)))
		case <-time.After(500 * time.Millisecond):
		}
		if time.Now().After(deadline) {
			_ = cmd.Process.Kill()
			w.True(false, "no ticket after 2 minutes: %s", w.Check(os.ReadFile(logPath)))
		}
	}

	mu.Lock()
	serving++
	mu.Unlock()
	go func() {
		<-exited
		mu.Lock()
		serving--
		// Only the one job off a resident image waits on `done`. A resident
		// process can fall to zero more than once, and must not close twice.
		if serving == 0 && !stays {
			close(done)
		}
		mu.Unlock()
	}()

	until := time.Now().Add(time.Duration(minutes) * time.Minute).UTC()
	version := strings.TrimSpace(string(w.Check(exec.Command("sendme", "--version").Output())))
	w.Report(fmt.Sprintf("sendme receive %s\n# serving %s (%s) for %d min, until %s UTC, with %s\n%s",
		ticket, send, obj, minutes, until.Format("15:04"), version, note))
}

// run runs a command for its effect, failing the job with its output.
func run(name string, args ...string) {
	out, err := exec.Command(name, args...).CombinedOutput()
	w.True(err == nil, "%s %s: %v: %s", name, strings.Join(args, " "), err, strings.TrimSpace(string(out)))
}

// executables counts the files under dir with the owner's x bit: the
// receiver's check that the archive kept the modes.
func executables(dir string) int {
	count := 0
	w.Must(filepath.WalkDir(dir, func(_ string, d fs.DirEntry, err error) error {
		if err != nil || !d.Type().IsRegular() {
			return err
		}
		if info, err := d.Info(); err == nil && info.Mode()&0o100 != 0 {
			count++
		}
		return nil
	}))
	return count
}
