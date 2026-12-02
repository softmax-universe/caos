// Read a test record, not run it. A failing test's verdict is data, not
// this reader's verdict. Only a bad request or an unreadable record fails.
package main

import (
	"caos/w"
	"fmt"
	"os"
	"os/exec"
	"regexp"
	"strings"
)

func recordText(hash, log string) (string, bool) {
	if !regexp.MustCompile(`^[0-9a-f]{40}$`).MatchString(hash) {
		return fmt.Sprintf("not a hash: %s\n\nPass the 40-character hash the caos-test report prints beside a test.\n", hash), true
	}
	want := "output"
	if log != "" {
		switch log {
		case "server", "runnerd", "redis", "serve":
			want = log + ".log"
		default:
			return "log must be server, runnerd, redis or serve\n", true
		}
	}
	if out, err := exec.Command("caos", "get-hash", hash, "/cas/rec").CombinedOutput(); err != nil {
		return fmt.Sprintf("no object %s on this server:\n\n%s", hash, out), true
	}
	info := w.Check(os.Stat("/cas/rec"))
	if !info.IsDir() {
		return hash + " is not a test record (it is a blob, not a tree)\n", true
	}
	if !w.Exists("/cas/rec/" + want) {
		entries := w.Check(os.ReadDir("/cas/rec"))
		names := make([]string, 0, len(entries))
		for _, e := range entries {
			names = append(names, e.Name())
		}
		return fmt.Sprintf("%s has no %s. It holds: %s\n\nA test record comes from the results/<test> entries of a caos-test run.\n", hash, want, strings.Join(names, " ")), true
	}
	var out strings.Builder
	for _, meta := range []string{"verdict", "seconds"} {
		if w.Exists("/cas/rec/" + meta) {
			fmt.Fprintf(&out, "%s: %s\n", meta, strings.TrimRight(w.Read("/cas/rec/"+meta), "\n"))
		}
	}
	fmt.Fprintf(&out, "---- %s ----\n%s", want, w.Read("/cas/rec/"+want))
	return out.String(), false
}

func main() {
	w.Main(func() {
		text, failed := recordText(w.Arg("hash"), w.Arg("log"))
		w.Answer(text, failed)
	})
}
