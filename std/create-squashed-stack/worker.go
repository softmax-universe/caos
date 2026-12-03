// The `create-squashed-stack` tool's worker. Its docs live in the sibling `.caos-expr`
// here-string, not in this header (SPEC, "CaosTools").
//
// A writer under the root contract (design/tool-contract.md). Args, under
// /cas/args:
//
//	root  the directory holding the plan and everything it names
//	plan  the path of the plan file, relative to root
//
// The plan names everything else, relative to root: `onto`, `into`, and one
// block per layer of `layer=`, `commit=` and `message=` lines.
//
// The result is {stdout, root, commit-message} or {stdout, failed}. `root` is
// the directory with `into` replaced by {<layer>: <squashed commit>}. It is
// built from links to the CAS entries it keeps, which `caos put` records by
// oid, so nothing is checked out.
//
// A refusal is a value: the agent reads it and acts (merges, fixes the plan).
// Only a broken environment is a job error.
package main

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"caos/w"
)

const (
	repo = "/tmp/squash-repo"
)

// in is the root as a folder: a tree as it is, a source tree's commit as its
// code tree. Set first thing in main.
var in string

// run runs a command and returns its trimmed stdout, failing the job on a
// non-zero exit with the command's stderr.
func run(name string, args ...string) string {
	out, code, stderr := try(name, args...)
	w.True(code == 0, "%s %s: exit %d: %s", name, strings.Join(args, " "), code, stderr)
	return out
}

// try runs a command and returns its trimmed stdout, exit code and stderr.
func try(name string, args ...string) (string, int, string) {
	cmd := exec.Command(name, args...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	code := 0
	if err != nil {
		var exit *exec.ExitError
		w.True(errors.As(err, &exit), "running %s: %v", name, err)
		code = exit.ExitCode()
	}
	return strings.TrimRight(stdout.String(), "\n"), code, strings.TrimSpace(stderr.String())
}

// entries lists a CAS folder's names in byte order, after fetching its listing.
func entries(dir string) []string {
	w.Get(dir)
	var names []string
	for _, e := range w.Check(os.ReadDir(dir)) {
		names = append(names, e.Name())
	}
	return names
}

func isOid(s string) bool {
	if len(s) != 40 && len(s) != 64 {
		return false
	}
	for _, c := range s {
		if !strings.ContainsRune("0123456789abcdef", c) {
			return false
		}
	}
	return true
}

// splitPath checks a session-relative path and splits it.
func splitPath(what, raw string) []string {
	path := strings.TrimSuffix(raw, "/")
	if path == "" || strings.HasPrefix(path, "/") {
		w.Refuse("%s must be a session-relative path, not %q", what, raw)
	}
	parts := strings.Split(path, "/")
	for _, part := range parts {
		if part == "" || part == "." || part == ".." {
			w.Refuse("%s must be a session-relative path without . or .., not %q", what, raw)
		}
	}
	return parts
}

// node finds a session path's entry without looking inside a source
// tree, and returns its CAS path, or "" when nothing is there.
func node(what, raw string) string {
	dir := in
	parts := splitPath(what, raw)
	for _, part := range parts[:len(parts)-1] {
		dir = filepath.Join(dir, part)
		if !w.Exists(dir) {
			return ""
		}
		if k := w.Kind(dir); k != "tree" {
			w.Refuse("%s (%s) passes through %s, which is a %s, not a folder", what, raw, part, k)
		}
		w.Get(dir)
	}
	target := filepath.Join(dir, parts[len(parts)-1])
	if !w.Exists(target) {
		return ""
	}
	return target
}

// commitOf resolves a plan's commit reference: a full hash, or the
// session path of a gitlink. It returns the commit's oid.
func commitOf(what, ref string) string {
	if isOid(ref) {
		dst := "/cas/ref-" + ref
		if _, code, _ := try("caos", "get-hash", ref, dst); code != 0 {
			w.Refuse("%s %s names no object; is it imported?", what, ref)
		}
		if k := w.Kind(dst); k != "commit" {
			w.Refuse("%s %s is a %s, not a commit", what, ref, k)
		}
		return ref
	}
	path := node(what, ref)
	if path == "" {
		w.Refuse("%s: no such path: %s", what, ref)
	}
	if k := w.Kind(path); k != "commit" {
		w.Refuse("%s (%s) is a %s, not a gitlink", what, ref, k)
	}
	return w.Hash(path)
}

// layer is one block of the plan, and the commit it resolves to.
type layer struct {
	name, ref, tip string
	message        []string
	line           int
}

type plan struct {
	onto, into string
	layers     []layer
}

// parse reads the plan: one key=value per line, `onto` and `into` once before
// the first `layer=`, then one block per layer.
func parse(text string) plan {
	var p plan
	names := map[string]bool{}
	for i, raw := range strings.Split(strings.TrimSuffix(text, "\n"), "\n") {
		n := i + 1
		line := strings.TrimSuffix(raw, "\r")
		if line == "" {
			continue
		}
		key, value, ok := strings.Cut(line, "=")
		if !ok {
			w.Refuse("plan line %d is not key=value: %q", n, line)
		}
		var cur *layer
		if len(p.layers) > 0 {
			cur = &p.layers[len(p.layers)-1]
		}
		switch key {
		case "onto", "into":
			if cur != nil {
				w.Refuse("plan line %d: %s must come before the first layer=", n, key)
			}
			field := &p.onto
			if key == "into" {
				field = &p.into
			}
			if *field != "" {
				w.Refuse("plan line %d: %s is given twice", n, key)
			}
			*field = value
		case "layer":
			if value == "" || value == "." || value == ".." || strings.Contains(value, "/") {
				w.Refuse("plan line %d: layer must be one path component, not %q", n, value)
			}
			if names[value] {
				w.Refuse("plan line %d: layer %s is given twice", n, value)
			}
			names[value] = true
			p.layers = append(p.layers, layer{name: value, line: n})
		case "commit":
			if cur == nil {
				w.Refuse("plan line %d: commit= must follow a layer=", n)
			}
			if cur.ref != "" {
				w.Refuse("plan line %d: layer %s has two commit= lines", n, cur.name)
			}
			cur.ref = value
		case "message":
			if cur == nil {
				w.Refuse("plan line %d: message= must follow a layer=", n)
			}
			cur.message = append(cur.message, value)
		default:
			w.Refuse("plan line %d: unknown key %q; the keys are onto, into, layer, commit and message", n, key)
		}
	}
	if p.onto == "" {
		w.Refuse("the plan has no onto=: the commit the first layer goes on, e.g. onto=mystack/00-base")
	}
	if p.into == "" {
		w.Refuse("the plan has no into=: where to write the squashed stack, e.g. into=publish/mystack")
	}
	if len(p.layers) == 0 {
		w.Refuse("the plan has no layer= blocks")
	}
	for _, l := range p.layers {
		if l.ref == "" {
			w.Refuse("layer %s (plan line %d) has no commit= line", l.name, l.line)
		}
		if strings.TrimSpace(strings.Join(l.message, "")) == "" {
			w.Refuse("layer %s (plan line %d) has no message= text", l.name, l.line)
		}
	}
	return p
}

// within reports whether path is at or below dir, both session paths.
func within(path, dir string) bool {
	return path == dir || strings.HasPrefix(path, dir+"/")
}

// checkInto refuses an `into` that would overwrite anything but a previous
// result: it must not hold the plan or anything the plan reads, and an
// existing `into` must be a folder of gitlinks only.
func checkInto(p plan, planPath string) string {
	into := strings.Join(splitPath("into", p.into), "/")
	reads := []string{planPath}
	if !isOid(p.onto) {
		reads = append(reads, p.onto)
	}
	for _, l := range p.layers {
		if !isOid(l.ref) {
			reads = append(reads, l.ref)
		}
	}
	for _, r := range reads {
		if within(strings.TrimSuffix(r, "/"), into) {
			w.Refuse("into (%s) holds %s, which the plan reads; choose a separate path, such as publish/<stack>", into, r)
		}
	}
	target := node("into", into)
	if target == "" {
		return into
	}
	if k := w.Kind(target); k != "tree" {
		w.Refuse("into (%s) is a %s; it must be a new path or a folder this tool wrote", into, k)
	}
	for _, name := range entries(target) {
		if w.Kind(filepath.Join(target, name)) != "commit" {
			w.Refuse("into (%s) holds %s, which is not a gitlink; it must be a new path or a folder this tool wrote", into, name)
		}
	}
	return into
}

// fetchGraph fetches the commit graph only (--filter=tree:0), as std/merge
// does: ancestry and the commits' own headers are all this reads, and a
// layer's tree is reused by oid rather than fetched.
func fetchGraph(onto string, ls []layer) {
	w.Must(os.MkdirAll(repo, 0o755))
	git := func(args ...string) { run("git", append([]string{"-C", repo}, args...)...) }
	git("init", "-q")
	git("remote", "add", "origin", os.Getenv("CAOS_SERVER_URL"))
	git("config", "extensions.partialClone", "origin")
	git("config", "remote.origin.promisor", "true")
	git("config", "remote.origin.partialclonefilter", "tree:0")
	args := []string{"fetch", "-q", "--filter=tree:0", "origin", onto}
	for _, l := range ls {
		args = append(args, l.tip)
	}
	git(args...)
}

// checkAncestry refuses a layer whose commit does not contain the one before
// it, or `onto` for the first, before anything is minted.
func checkAncestry(onto string, ls []layer) {
	below, belowTip := "onto", onto
	for _, l := range ls {
		_, code, stderr := try("git", "-C", repo, "merge-base", "--is-ancestor", belowTip, l.tip)
		switch code {
		case 0:
		case 1:
			w.Refuse("layer %s (%s) does not contain %s (%s). Merge %s into it first.",
				l.name, l.tip, below, belowTip, below)
		default:
			w.True(false, "git merge-base: exit %d: %s", code, stderr)
		}
		below, belowTip = "layer "+l.name, l.tip
	}
}

// mint makes each layer's squashed commit: the commit's tree on the one
// below, with its author and committer copied verbatim, never taken from the
// clock, so the same plan mints the same commits and an unchanged republish
// pushes nothing new.
func mint(onto string, ls []layer) []string {
	var commits []string
	parent := onto
	for i, l := range ls {
		raw := run("git", "-C", repo, "cat-file", "commit", l.tip)
		var tree, author, committer string
		for _, line := range strings.Split(raw, "\n") {
			if line == "" {
				break
			}
			switch {
			case strings.HasPrefix(line, "tree "):
				tree = strings.TrimPrefix(line, "tree ")
			case strings.HasPrefix(line, "author "):
				author = line
			case strings.HasPrefix(line, "committer "):
				committer = line
			}
		}
		body := fmt.Sprintf("tree %s\nparent %s\n%s\n%s\n\n%s\n",
			tree, parent, author, committer, strings.Join(l.message, "\n"))
		file := fmt.Sprintf("/tmp/squash-commit-%d", i)
		w.Must(os.WriteFile(file, []byte(body), 0o644))
		parent = w.Caos("put-commit", file, fmt.Sprintf("/cas/c%d", i))
		commits = append(commits, parent)
	}
	return commits
}

// rebuild stages `src` (a CAS folder, or "" for one that does not exist yet)
// at `dst`, with the path `parts` below it replaced by `node`. Each folder on
// the way is rebuilt from links to its other entries; nothing else is listed.
func rebuild(src, dst string, parts []string, node string) {
	w.Must(os.MkdirAll(dst, 0o755))
	head := parts[0]
	if src != "" {
		for _, name := range entries(src) {
			if name != head {
				w.Must(os.Symlink(filepath.Join(src, name), filepath.Join(dst, name)))
			}
		}
	}
	if len(parts) == 1 {
		w.Must(os.Symlink(node, filepath.Join(dst, head)))
		return
	}
	child := ""
	if src != "" && w.Exists(filepath.Join(src, head)) {
		child = filepath.Join(src, head)
	}
	rebuild(child, filepath.Join(dst, head), parts[1:], node)
}

func main() {
	w.Tool("FAILED: ", func() {

		in = w.RootDirectory("/cas/squash-code", "nothing is at the root path: root is the directory holding the plan and the stack, such as `.`")
		w.Get(in)
		planPath := strings.Join(splitPath("plan", w.Arg("plan")), "/")
		file := node("plan", planPath)
		if file == "" {
			w.Refuse("plan: no such path: %s", planPath)
		}
		if k := w.Kind(file); k != "blob" {
			w.Refuse("plan (%s) is a %s, not a file", planPath, k)
		}
		w.Get(file)
		p := parse(string(w.Check(os.ReadFile(file))))
		into := checkInto(p, planPath)
		onto := commitOf("onto", p.onto)
		for i := range p.layers {
			p.layers[i].tip = commitOf("layer "+p.layers[i].name+"'s commit", p.layers[i].ref)
		}
		fetchGraph(onto, p.layers)
		checkAncestry(onto, p.layers)
		commits := mint(onto, p.layers)

		const squashed = "/tmp/create-squashed-stack"
		w.Must(os.MkdirAll(squashed, 0o755))
		var report strings.Builder
		fmt.Fprintf(&report, "squashed onto %s into %s:\n", onto, into)
		for i, l := range p.layers {
			w.Must(os.Symlink(fmt.Sprintf("/cas/c%d", i), filepath.Join(squashed, l.name)))
			fmt.Fprintf(&report, "  %s/%s  %s\n", into, l.name, commits[i])
		}
		report.WriteString("Next: caos-std/publish-source each, bottom to top, with force=true and expected.\n")
		w.Caos("put", squashed, "/cas/squashed")

		rebuild(in, "/tmp/squash-root", strings.Split(into, "/"), "/cas/squashed")
		w.Caos("put", "/tmp/squash-root", "/cas/new-root")
		w.AnswerRoot("/cas/new-root", report.String(), "create-squashed-stack: "+into+"\n", false)
	})
}
