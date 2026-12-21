// std/sendme-import: receive what another machine sends with `sendme send
// <path>` (iroh) and return it unchanged: one file as a blob, anything else
// as a tree.
//
//	ticket  the ticket `sendme send` printed (starts with `blob`)
//
// The result is the import. It is cached on the ticket like any run, so a
// ticket transfers once, and its hash is what a caller pins
// (`--sdk:hash=<hash>`) rather than receiving again. So EVERY way a transfer
// can go wrong must fail the run, or the failure is cached as the import: a
// sender that is gone (bounded by a timeout), nothing received, an empty file.
//
// Not resident: no `affinity` is bound, so w.Serve runs one job and exits.
package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"caos/w"
)

// How long a receive may take before it is a failure. A sender that is not
// there makes sendme retry forever.
const timeout = "20m"

func main() {
	w.Serve(func(n int) {
		ticket := strings.Join(strings.Fields(w.Read("/cas/args/ticket")), "")
		w.True(strings.HasPrefix(ticket, "blob"), "ticket must start with `blob`, got %q", ticket)

		dir := fmt.Sprintf("/tmp/recv-%d", n)
		w.Must(os.MkdirAll(dir, 0o755))
		fmt.Fprintln(os.Stderr, string(w.Check(exec.Command("sendme", "--version").Output())))
		cmd := exec.Command("timeout", timeout, "sendme", "receive", ticket)
		cmd.Dir = dir
		cmd.Env = append(os.Environ(), "RUST_LOG=iroh=warn", "NO_COLOR=1")
		out, err := cmd.CombinedOutput()
		fmt.Fprintln(os.Stderr, tail(string(out), 40))
		w.True(err == nil, "sendme receive: %v", err)

		// sendme leaves its own state directories (.sendme-*) beside what
		// it received.
		var got []string
		for _, e := range w.Check(os.ReadDir(dir)) {
			if !strings.HasPrefix(e.Name(), ".sendme") {
				got = append(got, e.Name())
			}
		}
		w.True(len(got) > 0, "sendme: nothing received")
		if len(got) == 1 {
			path := filepath.Join(dir, got[0])
			info := w.Check(os.Lstat(path))
			if info.Mode().IsRegular() {
				w.True(info.Size() > 0, "sendme: received an empty file, %s", got[0])
				fmt.Fprintf(os.Stderr, "received %s, %d bytes\n", got[0], info.Size())
				w.Put(path, "/cas/out")
				return
			}
		}
		tree := fmt.Sprintf("/tmp/tree-%d", n)
		w.Must(os.MkdirAll(tree, 0o755))
		for _, name := range got {
			w.Must(os.Rename(filepath.Join(dir, name), filepath.Join(tree, name)))
		}
		fmt.Fprintf(os.Stderr, "received %d entries: %s\n", len(got), strings.Join(got, " "))
		w.Put(tree, "/cas/out")
	})
}

// tail is the last n lines of s: sendme's progress output can be long.
func tail(s string, n int) string {
	lines := strings.Split(strings.TrimRight(s, "\n"), "\n")
	if len(lines) > n {
		lines = lines[len(lines)-n:]
	}
	return strings.Join(lines, "\n")
}
