// std/go-build: compile a Go worker and return the binary alone.
//
//	src   the program: one Go file (`package main`), or a directory of them.
//	      A directory is copied whole, subdirectories included, except caos'
//	      own metadata (.caos-expr, DEPS, DEEP-DEPS), so an entry can pass
//	      itself as `--src:@=.`.
//
// The result is a blob: the executable, statically linked and stripped. A bare
// blob carries no mode, so whoever installs it sets the exec bit. It is
// what std/image-with-worker takes as `--worker`, which is how a Go worker
// gets to be RESIDENT (design/flake-images.md, "image-with-worker"): a
// script on std/go is bound by its caller as `worker1`, and a resident image
// must not run a program its caller binds. It is rustc's `--output=binary`
// for Go.
//
// THE PROGRAM IS BUILT INSIDE THE PRELUDE MODULE, as std/go's /worker runs a
// script inside it: the source lands in a copy of /gomod, so it imports
// `caos/w` and `github.com/bitfield/script` exactly as a script does, and the
// same file works either way. Nothing else is importable: the module's
// dependencies are vendored and the image has no module cache (GOPROXY=off).
//
// The build runs HERE, in std/go's own image, against its primed build cache:
// the image's environment (CGO_ENABLED=0, -mod=vendor, -trimpath) is the
// build's, so the binary needs no libc and runs on any image.
package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"caos/w"
)

const (
	src    = "/cas/args/src"
	module = "/tmp/go-build/module"
	binary = "/tmp/go-build/worker"
)

// What a directory source may not carry: the prelude module's own entries,
// which the copy would replace.
var reserved = map[string]bool{"go.mod": true, "go.sum": true, "vendor": true, "w": true}

// caos' metadata in an entry's directory: not part of the program.
var metadata = map[string]bool{".caos-expr": true, "DEPS": true, "DEEP-DEPS": true}

// run runs a command, failing with everything it printed.
func run(dir, name string, args ...string) {
	cmd := exec.Command(name, args...)
	cmd.Dir = dir
	out, err := cmd.CombinedOutput()
	w.True(err == nil, "%s %s: %v\n%s", name, strings.Join(args, " "), err, strings.TrimSpace(string(out)))
}

func main() {
	w.Main(func() {
		w.True(w.Exists(src), "go-build: --src is required: a Go file, or a directory of them")
		w.Get(src)

		// `cp -RL`: an image's contents are symlinks into /nix/store, so -R
		// would copy links. The store's modes come along, hence the chmod.
		w.Must(os.RemoveAll(filepath.Dir(module)))
		w.Must(os.MkdirAll(module, 0o755))
		run("/", "cp", "-RL", "/gomod/.", module)
		run("/", "chmod", "-R", "u+w", module)

		if w.Check(os.Stat(src)).IsDir() {
			copied := 0
			for _, entry := range w.Check(os.ReadDir(src)) {
				name := entry.Name()
				if metadata[name] {
					continue
				}
				w.True(!reserved[name],
					"go-build: --src has an entry named %s, which is the prelude module's own: "+
						"the program is built inside std/go/prelude and cannot bring a module of its own", name)
				w.GetAll(filepath.Join(src, name))
				run("/", "cp", "-RL", filepath.Join(src, name), filepath.Join(module, name))
				copied++
			}
			w.True(copied > 0, "go-build: --src is an empty directory")
		} else {
			// The name std/go's /worker gives a script.
			run("/", "cp", src, filepath.Join(module, "worker1.go"))
		}

		// Stripped (`-s -w`): the binary becomes a layer of an image, and a
		// worker is not debugged from its symbols.
		run(module, "go", "build", "-ldflags=-s -w", "-o", binary, ".")
		w.Put(binary, "/cas/out")
	})
}
