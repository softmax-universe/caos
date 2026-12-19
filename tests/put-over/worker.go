// tests/put-over — a WORKER test: no client, no repo, just this program in a
// std/go worker.
//
// `caos put --over` builds a tree from one that is there: each change puts a
// source at one path inside the base, or removes the path, and everything else
// is carried by its hash. This checks the command in a real /cas, where a
// source can be a placeholder the worker has never read and a commit-valued
// path has to arrive as a gitlink; the tree arithmetic itself is unit-tested
// beside the command (crates/caos, `put_over_tests`).
package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"caos/w"
)

// write makes the file at path, with its directories.
func write(path, content string) {
	w.True(os.MkdirAll(filepath.Dir(path), 0o755) == nil, "making the directory of "+path)
	w.True(os.WriteFile(path, []byte(content), 0o644) == nil, "writing "+path)
}

// refused runs `caos <args>` and returns what it said, having checked that it
// failed.
func refused(args ...string) string {
	out, err := exec.Command("caos", args...).CombinedOutput()
	w.True(err != nil, "caos "+strings.Join(args, " ")+" was accepted")
	return string(out)
}

func main() {
	w.Main(func() {
		w.Step("a base tree, and a commit of it")
		write("/tmp/base/keep.txt", "keep\n")
		write("/tmp/base/gone.txt", "gone\n")
		write("/tmp/base/sub/x.txt", "x\n")
		write("/tmp/base/sub/deep/z.txt", "z\n")
		w.Put("/tmp/base", "/cas/base")
		base := w.Hash("/cas/base")
		write("/tmp/commit", "tree "+base+"\n"+
			"author caos <test@caos> 1700000000 +0000\n"+
			"committer caos <test@caos> 1700000000 +0000\n\nbase\n")
		commit := w.Caos("put-commit", "/tmp/commit", "/cas/commit")

		w.Step("changes land on their paths")
		write("/tmp/new.txt", "new\n")
		write("/tmp/dir/a.txt", "a\n")
		write("/tmp/dir/inner/b.txt", "b\n")
		// /cas/base/sub is a placeholder: `put` left the base one level deep,
		// and nothing has fetched below it. It is taken by its hash.
		w.Caos("put", "--over:@=/cas/base", "/cas/built",
			"sub/y.txt", "/tmp/new.txt", // a file beside what is there
			"made/on/the/way", "/tmp/dir", // a directory, under ones that are not there
			"carried", "/cas/base/sub", // an object in the CAS, unread
			"link/repo", "/cas/commit", // a commit: a gitlink
			"gone.txt", "--rm")
		w.GetAll("/cas/built")
		w.GetAll("/cas/base")
		w.True(w.Read("/cas/built/sub/y.txt") == "new\n", "sub/y.txt is not the new file")
		w.True(w.Read("/cas/built/made/on/the/way/a.txt") == "a\n", "the directory did not arrive")
		w.True(w.Read("/cas/built/made/on/the/way/inner/b.txt") == "b\n", "the directory lost its inside")
		w.True(!w.Exists("/cas/built/gone.txt"), "--rm left gone.txt")

		w.Step("everything else is carried, as the same objects")
		w.True(w.Read("/cas/built/keep.txt") == "keep\n", "keep.txt changed")
		w.True(w.Read("/cas/built/sub/x.txt") == "x\n", "sub/x.txt changed")
		w.True(w.Hash("/cas/built/sub/deep") == w.Hash("/cas/base/sub/deep"),
			"the untouched directory beside a change is a different object")
		w.True(w.Hash("/cas/built/carried") == w.Hash("/cas/base/sub"),
			"a CAS source did not arrive as the object recorded there")
		w.True(w.Hash("/cas/built/sub") != w.Hash("/cas/base/sub"), "sub did not change")

		w.Step("a commit-valued source is a gitlink")
		w.True(w.Caos("kind", "/cas/built/link/repo") == "commit", "link/repo is not a commit")
		w.True(w.Hash("/cas/built/link/repo") == commit, "link/repo is not the commit put there")

		w.Step("a commit, by hash, stands for its tree")
		w.Caos("put", "--over="+commit, "/cas/of-commit", "sub", "--rm")
		w.GetAll("/cas/of-commit")
		w.True(!w.Exists("/cas/of-commit/sub"), "--rm left sub")
		w.True(w.Read("/cas/of-commit/keep.txt") == "keep\n", "the commit's tree was not the base")

		w.Step("a mistake is refused, by name, and records nothing")
		said := refused("put", "--over:@=/cas/base", "/cas/bad", "sub/nope", "--rm")
		w.True(strings.Contains(said, "--rm sub/nope"), "the wrong refusal: "+said)
		said = refused("put", "--over:@=/cas/base", "/cas/bad", "keep.txt/under", "/tmp/new.txt")
		w.True(strings.Contains(said, "keep.txt is not a directory"), "the wrong refusal: "+said)
		said = refused("put", "--over:@=/cas/base", "/cas/bad", "../out", "/tmp/new.txt")
		w.True(strings.Contains(said, "not a path inside a tree"), "the wrong refusal: "+said)
		said = refused("put", "--over:@=/cas/base", "/cas/bad")
		w.True(strings.Contains(said, "usage: put"), "the wrong refusal: "+said)
		w.True(!w.Exists("/cas/bad"), "a refused put recorded a result")

		w.Report("put-over: ALL PASS\n")
	})
}
