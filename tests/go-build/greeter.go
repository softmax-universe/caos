// The worker tests/go-build compiles and bakes into an image: it greets its
// `name` arg. It imports the prelude, as a script on std/go would.
package main

import (
	"strings"

	"caos/w"
)

func main() {
	w.Main(func() {
		name := strings.TrimSpace(w.Read("/cas/args/name"))
		w.Report("hello, " + name + ", from a compiled Go worker\n")
	})
}
