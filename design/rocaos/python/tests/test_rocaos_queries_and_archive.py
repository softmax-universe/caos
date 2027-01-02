"""``log``, ``ls_tree``, ``diff``, ``grep`` and archives on ``Store``, ``Reader`` and
``RemoteClient``. With ``ROCAOS_BIN`` the live server and the CLI's output are compared too."""

from __future__ import annotations

import io
import os
import random
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import rocaos
from rocaos import RemoteClient, Store, _query

GIT = "/usr/bin/git" if os.path.isfile("/usr/bin/git") else shutil.which("git")
BIN = os.environ.get("ROCAOS_BIN")
LONG = "deep/" + "n" * 120


def commit(store: Store, tree: str, parents: list[str], when: int) -> str:
    body = f"tree {tree}\n" + "".join(f"parent {p}\n" for p in parents)
    body += f"author A <a@example.invalid> {when} +0000\n"
    body += f"committer A <a@example.invalid> {when} +0000\n\nstep {when}\n"
    data = body.encode()
    return store.post_object(b"commit %d\0" % len(data) + data, algo=_algo(tree))


def _algo(oid: str) -> str:
    return "sha1" if len(oid) == 40 else "sha256"


def build(store: Store) -> tuple[str, str]:
    """Two commits on ``refs/heads/main``, a tag ``v1`` and a workspace ``ws`` with a mount."""
    text = "".join(f"line {i}\n" for i in range(40))
    first = {
        "a.txt": ("100644", text.encode()),
        "bin/run": ("100755", b"#!/bin/sh\necho needle\n"),
        "data.bin": ("100644", b"\0needle\n"),
        "link": ("120000", b"a.txt"),
        "same/one": ("100644", b"Needle here\nno newline"),
        "same/two": ("100644", b"Needle here\nno newline"),
        LONG: ("100644", b"x" * 1500 + b" needle\n"),
    }
    second = dict(first)
    second["a.txt"] = ("100644", text.replace("line 5\n", "five\n").replace("line 30\n", "").encode())
    second["new file"] = ("100644", b"needle\n")
    del second["data.bin"]
    commits: list[str] = []
    for when, files in enumerate((first, second), 1):
        leaves = [(p, m, store.post_blob(d)) for p, (m, d) in sorted(files.items())]
        tree = store.checkpoint_tree(leaves)
        commits.append(commit(store, tree, commits[-1:], when))
    store.set_git_ref("refs/heads/main", commits[-1])
    store.set_git_ref("refs/tags/v1", commits[0])
    data = store.workspace("data").create()
    data.put_bytes("same", b"needle in workspace\n")
    ws = store.workspace("ws").create()
    ws.put_bytes("top", b"needle in workspace\n")
    ws.mount("m1", data).mount("m2", data)
    return commits[0], commits[1]


class Queries:
    """Run against a ``Store``, a ``Reader`` and a ``RemoteClient``."""

    api: object
    first: str
    second: str

    def test_log(self) -> None:
        entries = self.api.log()
        self.assertEqual([e.oid for e in entries], [self.second, self.first])
        self.assertEqual(entries[0].parents, (self.first,))
        self.assertEqual((entries[0].timestamp, entries[0].message), (2, "step 2\n"))
        self.assertEqual([e.oid for e in self.api.log("v1")], [self.first])
        self.assertEqual(len(self.api.log(max_count=1)), 1)
        self.assertEqual(self.api.log(max_count=0), [])
        self.assertEqual([e.message for e in self.api.log(path="a.txt")], ["step 2\n", "step 1\n"])
        self.assertEqual([e.oid for e in self.api.log(path="same")], [self.first])
        self.assertEqual([e.oid for e in self.api.log(path="data.bin", max_count=1)], [self.second])
        with self.assertRaises(rocaos.RocaosNotFoundError):
            self.api.log("nothing")

    def test_ls_tree(self) -> None:
        top = self.api.ls_tree()
        self.assertEqual(
            [e.path for e in top], ["a.txt", "bin", "deep", "link", "new file", "same"]
        )
        self.assertEqual((top[1].mode, top[1].kind, top[1].size), ("040000", "tree", None))
        self.assertEqual([e.path for e in self.api.ls_tree(path="same")], ["same/one", "same/two"])
        run = self.api.ls_tree(path="bin/run")[0]
        self.assertEqual((run.mode, run.kind, run.size), ("100755", "blob", 22))
        self.assertIn(LONG, [e.path for e in self.api.ls_tree(recursive=True)])
        with self.assertRaises(rocaos.RocaosNotFoundError):
            self.api.ls_tree(path="a.txt/")

    def test_diff(self) -> None:
        patch = self.api.diff(self.first, self.second)
        self.assertEqual(patch, self.api.diff("v1"))
        self.assertIn("@@ -3,7 +3,7 @@\n line 2\n line 3\n line 4\n-line 5\n+five\n", patch)
        self.assertIn("Binary files a/data.bin and /dev/null differ\n", patch)
        self.assertIn('+++ b/new file\t\n', patch)
        self.assertNotIn("same/", patch)
        narrow = self.api.diff(self.first, context_lines=0, path_prefix="a.txt")
        self.assertIn("@@ -6 +6 @@\n-line 5\n+five\n@@ -31 +30,0 @@\n-line 30\n", narrow)
        self.assertEqual(self.api.diff("main", "main"), "")

    def test_grep(self) -> None:
        found = self.api.grep("needle")
        self.assertEqual(
            [(m.path, m.line_number) for m in found],
            [("bin/run", 2), (LONG, 1), ("new file", 1)],
        )
        self.assertEqual(found[1].line, "x" * 1500 + " needle")
        for fixed in (False, True):
            both = self.api.grep("NEEDLE here", ignore_case=True, fixed=fixed)
            self.assertEqual([m.path for m in both], ["same/one", "same/two"])
            self.assertEqual(
                self.api.grep("needle", fixed=fixed, path_prefix="./bin/")[0].line, "echo needle"
            )
        self.assertEqual(len(self.api.grep("line", path_prefix="a.txt", max_count=3)), 3)
        self.assertEqual(self.api.grep("line .", fixed=True), [])
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            self.api.grep("(")

    def test_blame(self) -> None:
        blame = self.api.blame("a.txt")
        self.assertEqual((blame.commit, blame.path, blame.total_lines), (self.second, "a.txt", 39))
        self.assertEqual(
            [(h.start, h.end, h.original_start, h.commit) for h in blame.hunks],
            [(1, 5, 1, self.first), (6, 6, 6, self.second), (7, 30, 7, self.first),
             (31, 39, 32, self.first)],
        )
        self.assertEqual((blame.hunks[1].lines, blame.hunks[1].previous_line), (("five",), 6))
        one, two = blame.commits[self.first], blame.commits[self.second]
        self.assertEqual((one.summary, one.previous, one.boundary), ("step 1", None, True))
        self.assertEqual((two.timestamp, two.previous, two.boundary), (2, self.first, False))
        self.assertFalse(one.shallow or two.shallow)
        some = self.api.blame("a.txt", "main", start_line=5, end_line=6)
        self.assertEqual([h.lines for h in some.hunks], [("line 4",), ("five",)])
        self.assertEqual(some, self.api.blame("./a.txt", start_line=6, end_line=5))
        self.assertEqual(self.api.blame("a.txt", "v1").total_lines, 40)
        self.assertEqual(self.api.blame("a.txt", start_line=39, end_line=99).hunks[0].end, 39)
        self.assertEqual(self.api.blame("same/two").hunks[0].lines, ("Needle here", "no newline"))
        for bad in ({"start_line": 40}, {"start_line": 0}, {"end_line": 0}):
            with self.assertRaises(rocaos.RocaosInvalidArgError):
                self.api.blame("a.txt", **bad)
        for path in ("same", "", "../a.txt"):
            with self.assertRaises(rocaos.RocaosInvalidArgError):
                self.api.blame(path)
        for path in ("nothing", "a.txt/"):
            with self.assertRaises(rocaos.RocaosNotFoundError):
                self.api.blame(path)

    def test_archive(self) -> None:
        for fmt in ("tar", "tar.gz"):
            data = self.api.archive_bytes(fmt=fmt, prefix="p")
            self.assertEqual(data, self.api.archive_bytes(fmt=fmt, prefix="p/"))
            with tarfile.open(fileobj=io.BytesIO(data)) as tar:
                self.assertEqual(tar.getmember("p/bin/run").mode, 0o755)
                self.assertEqual(tar.getmember("p/link").linkname, "a.txt")
                self.assertEqual(tar.extractfile("p/new file").read(), b"needle\n")
                self.assertIn("p/" + LONG, tar.getnames())
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out.tar"
            self.api.write_archive(out, fmt="tar")
            self.assertEqual(out.read_bytes(), self.api.archive_bytes(fmt="tar"))
            with self.assertRaises(rocaos.RocaosNotFoundError):
                self.api.write_archive(Path(tmp) / "no", "nothing")
            self.assertEqual(os.listdir(tmp), ["out.tar"])
        for bad in ({"prefix": "../x"}, {"fmt": "zip"}):
            with self.assertRaises(rocaos.RocaosInvalidArgError):
                self.api.archive_bytes(**bad)


class WorkspaceQueries(Queries):
    def test_workspace(self) -> None:
        paths = ["m1/same", "m2/same", "top"]
        self.assertEqual([e.path for e in self.api.ls_tree(workspace="ws", recursive=True)], paths)
        for fixed in (False, True):
            found = self.api.grep("needle", workspace="ws", fixed=fixed)
            self.assertEqual([m.path for m in found], paths)
        self.assertIn("+needle in workspace\n", self.api.diff("main", workspace="ws"))
        with tarfile.open(fileobj=io.BytesIO(self.api.archive_bytes(workspace="ws"))) as tar:
            self.assertEqual(tar.getnames(), ["m1", "m1/same", "m2", "m2/same", "top"])
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            self.api.ls_tree("main", workspace="ws")


class Case(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="rocaos_q_")
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.directory = self.tmp / "store"
        if BIN:  # so that `rocaos` can open it
            subprocess.run([BIN, "init", str(self.directory)], check=True, capture_output=True)
        self.store = Store.open(self.directory, sync_every_commit=False)
        self.addCleanup(self.store.close)
        self.first, self.second = build(self.store)


class StoreTest(WorkspaceQueries, Case):
    def setUp(self) -> None:
        super().setUp()
        self.api = self.store

    def test_each_blob_is_scanned_once(self) -> None:
        with mock.patch.object(_query, "scan", wraps=_query.scan) as scan:
            self.assertEqual(len(self.store.grep("needle", workspace="ws")), 3)
        self.assertEqual(scan.call_count, 1)

    def test_identical_subtrees_are_not_read(self) -> None:
        same = self.store.ls_tree(path="")[-1].oid
        with mock.patch.object(_query, "read_tree", wraps=_query.read_tree) as read:
            self.store.diff("v1", "main")
        self.assertNotIn(same, [call.args[1] for call in read.call_args_list])

    def test_commit_horizon(self) -> None:
        tree = self.store.log()[0].tree
        self.store.set_commit_horizon(1)
        head = commit(self.store, tree, [self.second], 3)
        self.store.set_git_ref("refs/heads/main", head)
        self.store.delete_ref("refs/tags/v1")
        for _ in range(4):
            self.store.gc_stage1()
            self.store.advance_epoch()
            self.store.gc_stage2()
        entries = self.store.log()
        self.assertEqual([e.oid for e in entries], [head, self.second])
        self.assertTrue(entries[-1].shallow)
        self.assertEqual([e.oid for e in self.store.log(path="a.txt")], [self.second])
        blame = self.store.blame("a.txt")
        self.assertEqual({h.commit for h in blame.hunks}, {self.second})
        self.assertTrue(blame.commits[self.second].shallow)
        self.assertTrue(blame.commits[self.second].boundary)

    def test_sha256(self) -> None:
        blob = self.store.post_blob(b"needle\n", algo="sha256")
        tree = self.store.checkpoint_tree([("f", "100644", blob)], algo="sha256")
        head = commit(self.store, tree, [], 1)
        self.store.set_git_ref("refs/heads/other", head)
        self.assertEqual(self.store.log(head)[0].tree, tree)
        self.assertEqual(self.store.grep("needle", head)[0].path, "f")
        self.assertEqual(self.store.blame("f", head).hunks[0].commit, head)
        empty = self.store.checkpoint_tree([], algo="sha256")
        self.assertIn("+needle\n", self.store.diff(empty, head))


class ReaderTest(Queries, Case):
    def setUp(self) -> None:
        super().setUp()
        self.api = self.store.reader()
        self.assertIsInstance(self.api, rocaos.SnapshotReader)
        self.addCleanup(self.api.close)

    def test_snapshot_refs(self) -> None:
        head = commit(self.store, self.store.log()[0].tree, [self.second], 3)
        self.store.set_git_ref("refs/heads/main", head)
        self.assertEqual(self.api.log()[0].oid, self.second)
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            self.api.ls_tree(workspace="ws")
        self.store.close()
        self.assertEqual(self.api.log()[0].oid, self.second)


@unittest.skipUnless(BIN, "set ROCAOS_BIN to the `rocaos` CLI to test a live server")
class RemoteTest(WorkspaceQueries, Case):
    def setUp(self) -> None:
        super().setUp()
        # What the CLI prints, taken before the server holds the store.
        self.expected = {
            "tar": self.store.archive_bytes(fmt="tar", prefix="p"),
            "ws": self.store.archive_bytes(workspace="ws", fmt="tar"),
        }
        self.local_diffs = {n: self.store.diff("v1", context_lines=n) for n in (0, 3, 8)}
        self.store.close()
        (self.tmp / "token").write_text("secret\n")
        server = subprocess.Popen(
            [BIN, "serve", str(self.directory), "--http", "127.0.0.1:0",
             "--bearer-token-file", str(self.tmp / "token")],
            stderr=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(server.communicate)
        self.addCleanup(server.kill)
        address = server.stderr.readline().split()[-1]
        self.api = RemoteClient(f"http://{address}", token="secret", timeout=30)

    def test_same_bytes_as_local(self) -> None:
        self.assertEqual(self.api.archive_bytes(fmt="tar", prefix="p"), self.expected["tar"])
        self.assertEqual(self.api.archive_bytes(workspace="ws", fmt="tar"), self.expected["ws"])
        for context, patch in self.local_diffs.items():
            self.assertEqual(self.api.diff("v1", context_lines=context), patch)


@unittest.skipUnless(GIT, "git is not installed")
class AnnotatedTagTest(Case):
    def test_imported_annotated_tag(self) -> None:
        src = self.tmp / "src"
        env = os.environ | {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
                            "GIT_AUTHOR_NAME": "T", "GIT_AUTHOR_EMAIL": "t@example.invalid",
                            "GIT_COMMITTER_NAME": "T", "GIT_COMMITTER_EMAIL": "t@example.invalid"}

        def git(*args: str) -> str:
            return subprocess.run([GIT, "-C", str(src), *args], env=env, check=True,
                                  capture_output=True, text=True).stdout

        src.mkdir()
        git("init", "-q", "-b", "main")
        (src / "f").write_text("needle\n")
        git("add", "f")
        git("commit", "-q", "-m", "one")
        git("tag", "-a", "-m", "annotated", "v2")
        self.store.import_git_repo(src)
        head = git("rev-parse", "HEAD").strip()
        with self.store.reader() as reader:
            for api in (self.store, reader):
                self.assertEqual([e.oid for e in api.log("v2")], [head])
                self.assertEqual(api.ls_tree("v2")[0].path, "f")
                self.assertEqual(api.grep("needle", git("rev-parse", "v2").strip())[0].path, "f")


@unittest.skipUnless(BIN, "set ROCAOS_BIN to the `rocaos` CLI to compare with it")
class CliParityTest(Case):
    def cli(self, *args: str) -> bytes:
        done = subprocess.run([BIN, *args], capture_output=True, check=False)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def test_random_patches(self) -> None:
        rng = random.Random(7)

        def content() -> bytes:
            lines = [rng.choice([b"a\n", b"b\n", b"c\n", b"\n", b"{\n", b"}\n"])
                     for _ in range(rng.randrange(30))]
            return b"".join(lines) + rng.choice([b"", b"end"])

        trees = []
        for _ in range(2):
            leaves = [(f"f{i:03}", rng.choice(["100644", "100755", "120000"]) if i % 9 == 0
                       else "100644", self.store.post_blob(content())) for i in range(200)]
            trees.append(self.store.checkpoint_tree(leaves))
        for i, tree in enumerate(trees):
            self.store.set_git_ref(f"refs/tags/t{i}", tree)
        patch = self.store.diff(*trees)
        self.store.close()
        self.assertEqual(patch.encode(), self.cli("diff", str(self.directory), *trees))


if __name__ == "__main__":
    unittest.main()
