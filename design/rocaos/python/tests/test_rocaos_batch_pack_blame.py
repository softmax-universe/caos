"""``Store.write_batch``, ``Store.ingest_pack``, the pack path of ``import_git_repo`` and
``blame`` against Git's and, with ``ROCAOS_BIN``, the CLI's."""

from __future__ import annotations

import json
import os
import random
import shutil
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

import rocaos
from rocaos import HeadStatus, RemoteClient, Store, gitrepo

GIT = "/usr/bin/git" if os.path.isfile("/usr/bin/git") else shutil.which("git")
BIN = os.environ.get("ROCAOS_BIN")
ALGOS = ("sha1", "sha256")
ENV = os.environ | {
    "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_AUTHOR_NAME": "T", "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "T", "GIT_COMMITTER_EMAIL": "t@example.invalid",
}


def git(directory: Path, *args: str, data: bytes = b"", when: int | None = None) -> bytes:
    env = ENV
    if when is not None:
        env = ENV | {"GIT_AUTHOR_DATE": f"@{when} +0000", "GIT_COMMITTER_DATE": f"@{when} +0000"}
    done = subprocess.run(
        [GIT, "-C", str(directory), *args], input=data, env=env, capture_output=True, check=False
    )
    assert done.returncode == 0, done.stderr
    return done.stdout


def oid_of(directory: Path, name: str) -> str:
    return git(directory, "rev-parse", name).decode().strip()


class Case(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="rocaos_bp_")
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.directory = self.tmp / "store"
        if BIN:  # so that `rocaos` can open it
            subprocess.run([BIN, "init", str(self.directory)], check=True, capture_output=True)
        self.store = Store.open(self.directory, sync_every_commit=False)
        self.addCleanup(lambda: self.store.close())

    def reopen(self) -> None:
        self.store.close(write_snapshot=False)
        self.store = Store.open(self.directory, sync_every_commit=False)

    def repo(self, name: str = "src", algo: str = "sha1") -> Path:
        path = self.tmp / name
        path.mkdir()
        git(path, "init", "-q", "-b", "main", f"--object-format={algo}")
        return path

    def commit(self, repo: Path, message: str, files: dict[str, bytes], when: int = 1) -> str:
        for path, data in files.items():
            (repo / path).write_bytes(data)
            git(repo, "add", path)
        git(repo, "commit", "-q", "--allow-empty", "-m", message, when=when)
        return oid_of(repo, "HEAD")


class WriteBatchTest(Case):
    def test_commit_makes_all_visible_at_once(self) -> None:
        for algo in ALGOS:
            with self.store.write_batch() as batch:
                self.assertIs(batch, self.store)
                blob = self.store.post_blob(b"one " + algo.encode(), algo=algo)
                self.assertIs(self.store.head_object(blob), HeadStatus.MISSING)
                with self.assertRaises(rocaos.RocaosNotFoundError):
                    self.store.get_object(blob)
            self.assertIs(self.store.head_object(blob), HeadStatus.LIVE)
            self.reopen()
            self.assertEqual(self.store.get_object(blob).data, b"one " + algo.encode())

    def test_exception_aborts(self) -> None:
        with self.assertRaises(KeyboardInterrupt):
            with self.store.write_batch():
                blob = self.store.post_blob(b"lost")
                raise KeyboardInterrupt
        self.assertIs(self.store.head_object(blob), HeadStatus.MISSING)
        with self.store.write_batch():  # the next one works, and posts are immediate after it
            pass
        self.assertIs(self.store.head_object(self.store.post_blob(b"kept")), HeadStatus.LIVE)

    def test_refused_batch_stores_nothing(self) -> None:
        tree = b"100644 f\0" + bytes(range(20))
        with self.assertRaises(rocaos.RocaosMissingDepError):
            with self.store.write_batch():
                blob = self.store.post_blob(b"with a dangling tree")
                self.store.post_object(b"tree %d\0" % len(tree) + tree)
        self.assertIs(self.store.head_object(blob), HeadStatus.MISSING)
        with self.assertRaises(rocaos.RocaosError):
            with self.store.write_batch():
                blob = self.store.post_blob(b"before a refused post")
                with self.assertRaises(rocaos.RocaosError):
                    self.store.post_object(b"nonsense")
        self.assertIs(self.store.head_object(blob), HeadStatus.MISSING)

    def test_not_nestable_nor_mixed_with_packs(self) -> None:
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            with self.store.write_batch():
                blob = self.store.post_blob(b"outer")
                with self.store.write_batch():
                    self.fail("nested")
        self.assertIs(self.store.head_object(blob), HeadStatus.MISSING)
        with self.store.write_batch():
            with self.assertRaises(rocaos.RocaosInvalidArgError):
                self.store.ingest_pack(b"PACK")
            with self.assertRaises(rocaos.RocaosInvalidArgError):
                self.store.import_git_repo(self.tmp)

    def test_other_threads_wait(self) -> None:
        done = threading.Event()
        oids: list[str] = []

        def post() -> None:
            oids.append(self.store.post_blob(b"from another thread"))
            done.set()

        thread = threading.Thread(target=post)
        with self.assertRaises(RuntimeError):
            with self.store.write_batch():
                thread.start()
                self.assertFalse(done.wait(0.2))
                raise RuntimeError
        thread.join()
        self.assertIs(self.store.head_object(oids[0]), HeadStatus.LIVE)

    def test_close_inside(self) -> None:
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            with self.store.write_batch():
                blob = self.store.post_blob(b"dropped")
                self.store.close()
        self.store = Store.open(self.directory)
        self.assertIs(self.store.head_object(blob), HeadStatus.MISSING)


@unittest.skipUnless(GIT, "git is not installed")
class IngestPackTest(Case):
    def pack(self, algo: str) -> tuple[bytes, Path, str]:
        repo = self.repo(algo, algo)
        text = b"".join(b"%s line %d\n" % (algo.encode(), i) for i in range(500))
        self.commit(repo, "one", {"f": text})
        head = self.commit(repo, "two", {"f": text + b"more\n"})
        pack = git(repo, "pack-objects", "--all", "--stdout", "--delta-base-offset", "-q")
        return pack, repo, head

    def test_ingest(self) -> None:
        for algo in ALGOS:
            pack, repo, head = self.pack(algo)
            with self.assertRaises(rocaos.RocaosCorruptionError):
                self.store.ingest_pack(pack[:-1], algo=algo)
            self.assertIs(self.store.head_object(head), HeadStatus.MISSING)
            info = getattr(self.store, f"ingest_pack_{algo}")(memoryview(pack))
            self.assertEqual((info.object_count, info.tag_count), (6, 0))
            self.assertEqual(
                self.store.get_object(head).data, git(repo, "cat-file", "commit", head)
            )

    def test_missing_dependency_and_arguments(self) -> None:
        repo = self.pack("sha1")[1]
        head = oid_of(repo, "HEAD")
        alone = git(repo, "pack-objects", "--stdout", "-q", data=f"{head}\n".encode())
        with self.assertRaises(rocaos.RocaosMissingDepError):
            self.store.ingest_pack(alone)
        self.assertIs(self.store.head_object(head), HeadStatus.MISSING)
        for pack, algo in ((b"", "sha1"), (alone, "md5")):
            with self.assertRaises(rocaos.RocaosInvalidArgError):
                self.store.ingest_pack(pack, algo=algo)


@unittest.skipUnless(GIT, "git is not installed")
class ImportTest(Case):
    def source(self, algo: str = "sha1") -> Path:
        repo = self.repo(f"src-{algo}", algo)
        self.commit(repo, "one", {"f": b"first\n"})
        git(repo, "tag", "-a", "-m", "inner", "inner")
        git(repo, "tag", "-a", "-m", "outer", "outer", oid_of(repo, "inner"))
        git(repo, "update-ref", "refs/blobs/f", oid_of(repo, "HEAD:f"))
        git(repo, "update-ref", "refs/trees/t", oid_of(repo, "HEAD^{tree}"))
        return repo

    def check(self, repo: Path, algo: str) -> None:
        out = self.tmp / f"out-{algo}"
        self.store.export_git_repo(out, algo=algo)  # runs `git fsck --full` and compares refs
        listing = ("for-each-ref", "--format=%(objectname) %(refname)")
        self.assertEqual(git(out, *listing), git(repo, *listing))

    def test_one_pack_of_what_is_missing(self) -> None:
        for algo in ALGOS:
            repo = self.source(algo)
            name = f"ingest_pack_{algo}"
            with mock.patch.object(self.store, name, wraps=getattr(self.store, name)) as ingest:
                first = self.store.import_git_repo(repo)
                self.assertEqual((first.objects, first.objects_stored), (5, 5))
                again = self.store.import_git_repo(repo)
                self.assertEqual((again.objects, again.objects_stored), (5, 0))
                self.assertEqual(ingest.call_count, 1)
                self.commit(repo, "two", {"f": b"second\n"}, 2)
                more = self.store.import_git_repo(repo)
                self.assertEqual((more.objects, more.objects_stored), (8, 3))
                self.assertEqual(ingest.call_count, 2)
            self.check(repo, algo)

    def test_too_large_for_one_batch(self) -> None:
        repo = self.source()
        with mock.patch.object(gitrepo, "_MAX_BATCH_BYTES", 0):
            result = self.store.import_git_repo(repo)
        self.assertEqual((result.objects, result.objects_stored), (5, 5))
        self.check(repo, "sha1")

    def test_empty_repository(self) -> None:
        result = self.store.import_git_repo(self.repo())
        self.assertEqual((result.refs, result.objects, result.objects_stored), ({}, 0, 0))


@unittest.skipUnless(GIT, "git is not installed")
class BlameParityTest(Case):
    """A random history with merges, compared with ``git blame`` and ``rocaos blame``."""

    def history(self) -> Path:
        rng = random.Random(11)
        repo = self.repo()
        lines = [b"line %d\n" % i for i in range(60)]
        tick = iter(range(100, 10_000))

        def edit(current: list[bytes], low: int, high: int) -> list[bytes]:
            out = list(current)
            at = rng.randrange(low, high)
            out[at : at + rng.randrange(3)] = [
                b"new %d\n" % rng.randrange(10**9) for _ in range(rng.randrange(1, 4))
            ]
            return out

        self.commit(repo, "base", {"f": b"".join(lines)}, next(tick))
        for round_ in range(5):
            git(repo, "checkout", "-q", "-b", f"side{round_}")
            side = edit(lines, 0, 10)
            self.commit(repo, "side", {"f": b"".join(side)}, next(tick))
            git(repo, "checkout", "-q", "main")
            ours = edit(lines, len(lines) - 15, len(lines) - 3)
            self.commit(repo, "ours", {"f": b"".join(ours)}, next(tick))
            git(repo, "merge", "-q", "--no-edit", f"side{round_}", when=next(tick))
            lines = (repo / "f").read_bytes().splitlines(keepends=True)
        self.commit(repo, "latin-1", {"f": b"".join(lines) + b"caf\xe9\r\nend"}, next(tick))
        self.store.import_git_repo(repo)
        return repo

    def test_same_attribution_as_git(self) -> None:
        repo = self.history()
        porcelain = git(repo, "blame", "--no-indent-heuristic", "--line-porcelain", "f")
        expected = []
        for line in porcelain.split(b"\n"):
            words = line.split(b" ")
            if len(words[0]) == 40:
                expected.append((words[0].decode(), int(words[1])))
        blame = self.store.blame("f")
        got = [
            (h.commit, h.original_start + i) for h in blame.hunks for i in range(len(h.lines))
        ]
        self.assertEqual(got, expected)
        self.assertEqual(blame.hunks[-1].lines[-2:], ("caf\udce9\r", "end"))

    @unittest.skipUnless(BIN, "set ROCAOS_BIN to the `rocaos` CLI to compare with it")
    def test_same_as_cli_and_server(self) -> None:
        self.history()
        whole = self.store.blame("f")
        part = self.store.blame("f", start_line=20, end_line=40)
        self.store.close()
        done = subprocess.run(
            [BIN, "blame", str(self.directory), "f", "--json"], capture_output=True, check=True
        )
        reply = json.loads(done.stdout)
        self.assertEqual(
            [(h["start"], h["commit"], h["previous_line"]) for h in reply["hunks"]],
            [(h.start, h.commit, h.previous_line) for h in whole.hunks],
        )
        self.assertEqual(
            {k: v["previous"] for k, v in reply["commits"].items()},
            {k: v.previous for k, v in whole.commits.items()},
        )
        server = subprocess.Popen(
            [BIN, "serve", str(self.directory), "--http", "127.0.0.1:0"],
            stderr=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(server.communicate)
        self.addCleanup(server.kill)
        api = RemoteClient(f"http://{server.stderr.readline().split()[-1]}", timeout=30)
        self.assertEqual(api.blame("f"), whole)  # including the line that is not UTF-8
        self.assertEqual(api.blame("f", start_line=20, end_line=40), part)


if __name__ == "__main__":
    unittest.main()
