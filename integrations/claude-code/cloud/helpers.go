// Canonical helpers for the standalone go-run entrypoints.
//
//go:generate python3 generate_helpers.py
package cloudhelpers

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// BEGIN lock
// What a client repo declares: which caos (flake.lock) and where it mounts that
// caos' std/ in its own evaluated tree (.caos-expr's --output-path).
type pin struct {
	typ     string
	owner   string
	repo    string
	url     string
	rev     string
	stdPath string
}

func (p pin) slug() string { return p.owner + "/" + p.repo }

// WHICH PIN IS READ, and why it is not arbitrary: flake.lock. The .caos-expr
// carries the same revision, and std/flake-input-loader refuses a tree whose
// expression and lockfile disagree, so drift is loud wherever it is read from
// -- and the lockfile is the easier parse.
//
// The node walk is the loader's own (`locked_input` in its src/main.rs):
// nodes.<root>.inputs.<name> maps the input name to a node KEY, and only that
// node's `locked` section is authoritative. Guessing the key from the name
// works until someone renames an input.
func readLock(path, input string) (pin, error) {
	var p pin
	data, err := os.ReadFile(path)
	if err != nil {
		return p, err
	}
	var lock struct {
		Root  string `json:"root"`
		Nodes map[string]struct {
			// A `follows` input is an ARRAY rather than a node key, and carries
			// no lock of its own; decoding per-input is what lets it be skipped
			// rather than failing the whole file.
			Inputs map[string]json.RawMessage `json:"inputs"`
			Locked struct {
				Type  string `json:"type"`
				Owner string `json:"owner"`
				Repo  string `json:"repo"`
				URL   string `json:"url"`
				Rev   string `json:"rev"`
			} `json:"locked"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(data, &lock); err != nil {
		return p, fmt.Errorf("%s is not readable as a flake.lock: %v", path, err)
	}
	root := lock.Root
	if root == "" {
		root = "root"
	}
	var key string
	if err := json.Unmarshal(lock.Nodes[root].Inputs[input], &key); err != nil || key == "" {
		return p, fmt.Errorf("%s does not lock an input called %q", path, input)
	}
	node, ok := lock.Nodes[key]
	if !ok {
		return p, fmt.Errorf("%s names input node %q, which it does not define", path, key)
	}
	p = pin{
		typ:   node.Locked.Type,
		owner: node.Locked.Owner,
		repo:  node.Locked.Repo,
		url:   node.Locked.URL,
		rev:   node.Locked.Rev,
	}
	if p.rev == "" {
		return p, fmt.Errorf("the %q input is not pinned to a commit (no rev in %s)", input, path)
	}
	return p, nil
}

// The directory of a client repo that holds its pin: `caos-std/` when that
// directory carries a flake.lock, the repo root otherwise.
//
// A repo may keep the flake and the root expression in `caos-std/` (the
// loader's `--output-path=.` then replaces that directory with caos' std), so
// that what the loader is keyed on -- the directory it is run over -- does not
// change every time the session does. Both layouts are supported: a repo that
// builds with its own root flake keeps the pin at the root.
func pinDir(repoDir string) string {
	nested := filepath.Join(repoDir, "caos-std")
	if _, err := os.Stat(filepath.Join(nested, "flake.lock")); err == nil {
		return nested
	}
	return repoDir
}

// END lock

// BEGIN shell
func shellQuote(s string) string {
	return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'"
}

func clientWrapper(stale, binary, version string) string {
	return "#!/bin/bash\n" +
		"if [ -e " + shellQuote(stale) + " ]; then cat -- " + shellQuote(stale) + " >&2; exit 2; fi\n" +
		"default_rev=" + shellQuote(version) + "\n" +
		"export CAOS_REV=\"${CAOS_REV:-$default_rev}\"\n" +
		"exec -a \"$(basename \"$0\")\" " + shellQuote(binary) + " \"$@\"\n"
}

// END shell
