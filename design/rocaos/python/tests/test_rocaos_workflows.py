"""Directory sync, Git import/export and ``RemoteClient``."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import threading
import unittest
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import rocaos
from rocaos import RemoteClient, Store
from rocaos._ignore import Rules, ignored

GIT = "/usr/bin/git" if os.path.isfile("/usr/bin/git") else shutil.which("git")
ENV = os.environ | {
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_AUTHOR_NAME": "T",
    "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "T",
    "GIT_COMMITTER_EMAIL": "t@example.invalid",
}
ALGOS = ("sha1", "sha256")


def git(where: Path, *args: str) -> str:
    done = subprocess.run(
        [GIT, "-C", str(where), *args], env=ENV, capture_output=True, text=True, check=False
    )
    if done.returncode != 0:
        raise AssertionError(f"git {args}: {done.stderr}")
    return done.stdout


def write(root: Path, name: str, text: str) -> None:
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def files(root: Path) -> list[str]:
    return sorted(
        str(p.relative_to(root))
        for p in root.rglob("*")
        if (p.is_symlink() or p.is_file()) and ".rocaos-sync" not in p.parts
    )


class Case(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="rocaos_wf_")
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.store = Store.open(self.tmp / "store", sync_every_commit=False)
        self.addCleanup(self.store.close)


@unittest.skipUnless(GIT, "git is not installed")
class GitWorkflowTest(Case):
    def source(self, algo: str) -> Path:
        src = self.tmp / f"src-{algo}"
        src.mkdir()
        git(src, "init", "-q", "-b", "main", f"--object-format={algo}")
        write(src, "README", "hello\n")
        write(src, "pkg/mod.py", "x = 1\n" * 200)
        write(src, "bin/run", "#!/bin/sh\n")
        (src / "bin/run").chmod(0o755)
        (src / "link").symlink_to("README")
        git(src, "add", "-A")
        gitlink = "1" * (40 if algo == "sha1" else 64)
        git(src, "update-index", "--add", "--cacheinfo", f"160000,{gitlink},vendor/dep")
        git(src, "commit", "-q", "-m", "one")
        git(src, "tag", "-a", "-m", "first", "v1")
        git(src, "tag", "light")
        git(src, "checkout", "-q", "-b", "feature")
        write(src, "feature.txt", "f\n")
        git(src, "add", "feature.txt")
        git(src, "commit", "-q", "-m", "two")
        git(src, "checkout", "-q", "main")
        return src

    def test_import_branch_sync_and_export(self) -> None:
        for algo in ALGOS:
            with self.subTest(algo=algo):
                self.scenario(algo)

    def scenario(self, algo: str) -> None:
        src = self.source(algo)
        imported = self.store.import_git_repo(src)
        self.assertEqual(imported.head, "refs/heads/main")
        self.assertEqual(
            set(imported.refs),
            {"refs/heads/main", "refs/heads/feature", "refs/tags/v1", "refs/tags/light"},
        )
        self.assertEqual(imported.objects, imported.objects_stored)
        self.assertEqual(self.store.git_refs(algo=algo), imported.refs)
        self.assertEqual(self.store.import_git_repo(src / ".git").objects_stored, 0)

        main = imported.refs["refs/heads/main"]
        base = self.store.workspace(f"{algo}-base", algo=algo).create()
        self.assertEqual(base.load_tree(main), 5)
        self.assertEqual(base.checkpoint(), git(src, "rev-parse", "main^{tree}").strip())

        for trial in ("a", "b"):
            branch = self.store.workspace(f"{algo}-{trial}", algo=algo).create()
            branch.mount("repo", base)
            work = self.tmp / f"{algo}-{trial}"
            first = branch.materialize_to_dir(work)
            self.assertEqual((first.written, first.hashed), (4, 0))
            repo = work / "repo"
            self.assertEqual(os.readlink(repo / "link"), "README")
            self.assertEqual((repo / "bin/run").stat().st_mode & 0o777, 0o755)
            self.assertEqual((repo / "README").stat().st_mode & 0o777, 0o644)
            self.assertTrue((repo / "vendor/dep").is_dir())

            # Nothing changed: nothing is read, written, or taken out of its mount.
            step = branch.step_id()
            again = branch.materialize_to_dir(work)
            self.assertEqual((again.written, again.unchanged, again.hashed), (0, 4, 0))
            clean = branch.sync_from_dir(work)
            self.assertEqual(
                (clean.added, clean.modified, clean.deleted, clean.hashed), (0, 0, 0, 0)
            )
            self.assertEqual(branch.step_id(), step)

            write(repo, "README", f"trial {trial}\n")
            write(repo, "new/result.txt", trial)
            (repo / "pkg/mod.py").unlink()
            synced = branch.sync_from_dir(work)
            self.assertEqual(
                (synced.added, synced.modified, synced.deleted, synced.unchanged, synced.hashed),
                (1, 1, 1, 3, 2),
            )

            write(work, "stray.txt", "extra")
            write(work, "stray/deeper/x", "extra")
            kept = branch.materialize_to_dir(work)
            self.assertEqual((kept.written, kept.deleted), (0, 0))
            pruned = branch.materialize_to_dir(work, delete_extra=True)
            self.assertEqual(pruned.deleted, 2)
            self.assertFalse((work / "stray").exists())
            self.assertTrue((repo / "vendor/dep").is_dir())

            tree = branch.leaves()
            self.assertEqual(tree["repo/vendor/dep"][0], "160000")
            self.assertNotIn("repo/pkg/mod.py", tree)
            root = self.store.subtree(branch.checkpoint(), "repo")
            message = (
                f"tree {root}\nparent {main}\nauthor T <t@example.invalid> 0 +0000\n"
                f"committer T <t@example.invalid> 0 +0000\n\ntrial {trial}\n"
            ).encode()
            head = self.store.post_object(
                b"commit %d\0" % len(message) + message, algo=algo
            )
            self.store.set_git_ref(f"refs/heads/trial-{trial}", head, "")

        # The other trial and the base are untouched.
        self.assertNotEqual(
            (self.tmp / f"{algo}-a/repo/README").read_text(),
            (self.tmp / f"{algo}-b/repo/README").read_text(),
        )
        self.assertEqual(len(base.leaves()), 5)

        out = self.tmp / f"{algo}-out.git"
        exported = self.store.export_git_repo(out, algo=algo)
        git(out, "fsck", "--full", "--strict")
        self.assertEqual(exported.head, "refs/heads/main")
        self.assertEqual(exported.shallow, ())
        for name in imported.refs:
            self.assertEqual(git(out, "rev-parse", name).strip(), imported.refs[name])
        self.assertEqual(git(out, "cat-file", "-t", "v1").strip(), "tag")
        self.assertEqual(git(out, "show", "trial-a:README"), "trial a\n")
        self.assertIn("160000 commit", git(out, "ls-tree", "-r", "trial-b"))

    def test_shallow_horizon_export(self) -> None:
        src = self.source("sha1")
        for i in range(6):
            git(src, "commit", "-q", "--allow-empty", "-m", f"c{i}")
        self.store.import_git_repo(src)
        self.store.set_commit_horizon(2)
        for _ in range(3):
            self.store.advance_epoch()
        self.store.gc_stage1()
        out = self.tmp / "out.git"
        exported = self.store.export_git_repo(out, algo="sha1")
        # The tags keep the first commit, which bounds the feature branch's history.
        self.assertTrue(exported.shallow)
        self.assertEqual((out / "shallow").read_text().split(), list(exported.shallow))
        self.assertEqual(git(out, "rev-list", "--count", "main").strip(), "3")

        clone = self.tmp / "shallow"
        git(self.tmp, "clone", "-q", "--depth=1", out.as_uri(), str(clone))
        with self.assertRaises(rocaos.RocaosMissingDepError):
            self.store.import_git_repo(clone)
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            self.store.export_git_repo(out)


class DirectoryTest(Case):
    def workspace(self) -> rocaos.Workspace:
        return self.store.workspace("w").create()

    def test_gitignore_and_tracked_files(self) -> None:
        work = self.tmp / "work"
        write(work, ".gitignore", "*.log\nbuild/\n!keep.log\n")
        for name in ("a.log", "keep.log", "build/out", "src/build", "src/x.log", ".git/config"):
            write(work, name, name)
        ws = self.workspace()
        ws.sync_from_dir(work)
        self.assertEqual(sorted(ws.leaves()), [".gitignore", "keep.log", "src/build"])

        # Ignored files survive delete_extra.
        ws.materialize_to_dir(work, delete_extra=True)
        self.assertEqual(
            files(work),
            sorted([".git/config", ".gitignore", "a.log", "build/out", "keep.log",
                    "src/build", "src/x.log"]),
        )
        # A tracked file is synced although ignored.
        ws.put_bytes("build/out", b"tracked")
        ws.sync_from_dir(work)
        self.assertIn("build/out", ws.leaves())

        ws.sync_from_dir(work, ignore_git=False)
        self.assertIn("a.log", ws.leaves())
        self.assertNotIn(".git/config", ws.leaves())

    def test_changes_of_type_and_same_size_edits(self) -> None:
        work = self.tmp / "work"
        write(work, "a", "1111")
        write(work, "d/f", "f")
        ws = self.workspace()
        ws.sync_from_dir(work)
        write(work, "a", "2222")
        self.assertEqual(ws.sync_from_dir(work).modified, 1)

        other = self.tmp / "other"
        ws.materialize_to_dir(other)
        (work / "a").unlink()
        write(work, "a/inner", "i")
        shutil.rmtree(work / "d")
        write(work, "d", "file now")
        ws.sync_from_dir(work)
        # "a" becomes a directory and "d" a file.
        ws.materialize_to_dir(other, delete_extra=True)
        self.assertEqual(files(other), ["a/inner", "d"])

    def test_checkout_never_leaves_the_directory(self) -> None:
        outside = self.tmp / "outside"
        outside.mkdir()
        work = self.tmp / "work"
        work.mkdir()
        (work / "d").symlink_to(outside)
        ws = self.workspace()
        ws.put_bytes("d/f", b"x")
        with self.assertRaises(rocaos.RocaosError):
            ws.materialize_to_dir(work)
        ws.materialize_to_dir(work, delete_extra=True)
        self.assertEqual(list(outside.iterdir()), [])
        self.assertEqual((work / "d/f").read_bytes(), b"x")

        blob = self.store.post_blob(b"x")
        for name in (b"..", b".git", b".GIT"):
            body = b"100644 " + name + b"\0" + bytes.fromhex(blob)
            try:
                tree = self.store.post_object(b"tree %d\0" % len(body) + body)
                ws.load_tree(tree)
                ws.materialize_to_dir(self.tmp / "evil")
            except rocaos.RocaosInvalidArgError:
                continue
            self.fail(f"{name!r} was checked out")

    @unittest.skipUnless(GIT, "git is not installed")
    def test_ignore_rules_agree_with_git(self) -> None:
        text = "a*\n!ab\n/top\nsub/*.c\n**/deep\nx/**/y\nz/**\n[0-9]?\nq[!a]\ndir/\n\\#h\n"
        names = [
            "a1", "ab", "m/ac", "top", "m/top", "sub/f.c", "m/sub/f.c", "deep", "m/n/deep",
            "x/y", "x/1/2/y", "z/k", "zz", "7z", "77x", "qa", "qb", "dir/in", "m/dir", "#h",
        ]
        repo = self.tmp / "repo"
        repo.mkdir()
        git(repo, "init", "-q")
        write(repo, ".gitignore", text)
        for name in names:
            write(repo, name, "")
        untracked = set(git(repo, "ls-files", "--others", "--exclude-standard").split())
        rules = [Rules("", text.encode())]
        for name in names:
            parts = name.split("/")
            mine = any(
                ignored(rules, "/".join(parts[:i]), i < len(parts))
                for i in range(1, len(parts) + 1)
            )
            self.assertEqual(mine, name not in untracked, name)


class _Mock(BaseHTTPRequestHandler):
    """The parts of ``rocaos serve`` that ``RemoteClient`` speaks."""

    def log_message(self, *args: object) -> None:
        pass

    def reply(self, status: int, body: bytes | str | dict, headers: dict | None = None) -> None:
        if isinstance(body, dict):
            body = json.dumps(body)
        body = body.encode() if isinstance(body, str) else body
        self.send_response(status)
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def handle_request(self) -> None:
        state = self.server
        url = urllib.parse.urlsplit(self.path)
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        if url.path == "/healthz":
            return self.reply(200, {"ok": True})
        if url.path == "/redirect/healthz":
            return self.reply(302, "", {"Location": "/healthz"})
        if self.headers.get("Authorization") != "Bearer secret":
            return self.reply(401, "authentication required")
        match self.command, url.path:
            case "GET", "/admin/stats":
                return self.reply(200, {"ok": True, "sha1_refs": len(state.refs)})
            case "GET", "/metrics":
                return self.reply(200, "# EOF\n")
            case "POST", "/object":
                algo = urllib.parse.parse_qs(url.query)["format"][0]
                oid = hashlib.new(algo, body).hexdigest()
                state.objects[oid] = body
                return self.reply(200, oid)
            case "GET", path if path.startswith("/object/"):
                raw = state.objects.get(path[8:])
                return self.reply(404, "missing") if raw is None else self.reply(200, raw)
            case "GET", "/ref":
                oid = state.refs.get(urllib.parse.parse_qs(url.query)["name"][0])
                return self.reply(404, "ref missing") if oid is None else self.reply(200, oid)
            case "POST", "/ref":
                form = dict(urllib.parse.parse_qsl(body.decode(), keep_blank_values=True))
                if "old" in form and form["old"] != state.refs.get(form["name"], ""):
                    return self.reply(409, "stale ref")
                if form["new"]:
                    state.refs[form["name"]] = form["new"]
                else:
                    state.refs.pop(form["name"], None)
                return self.reply(200, "ok")
            case "POST", "/admin/scrub":
                return self.reply(200, {"ok": True, "findings": []})
            case "POST", "/admin/backup":
                return self.reply(200, {"ok": True, **json.loads(body)})
            case "POST", "/admin/gc":
                return self.reply(200, {"ok": True, **json.loads(body)})
        return self.reply(404, "not found")

    do_GET = do_POST = handle_request


def _exercise(case: unittest.TestCase, client: RemoteClient) -> None:
    case.assertTrue(client.health())
    raw = b"blob 5\0hello"
    for algo in ALGOS:
        oid = client.post_object(raw, algo=algo)
        got = client.get_object(oid)
        case.assertEqual((got.kind, got.data), ("blob", b"hello"))
    with case.assertRaises(rocaos.RocaosNotFoundError):
        client.get_object("2" * 40)
    tree = b"tree 0\0"
    message = (
        f"tree {client.post_object(tree)}\nauthor T <t@example.invalid> 0 +0000\n"
        "committer T <t@example.invalid> 0 +0000\n\nm\n"
    ).encode()
    head = client.post_object(b"commit %d\0" % len(message) + message)
    client.cas_ref("refs/heads/main", head, "")
    case.assertEqual(client.get_ref("refs/heads/main"), head)
    with case.assertRaises(rocaos.RocaosCasConflictError):
        client.cas_ref("refs/heads/main", head, "")
    case.assertEqual(client.stats()["sha1_refs"], 1)
    case.assertTrue(client.metrics().endswith("# EOF\n"))
    case.assertTrue(client.scrub()["ok"])
    case.assertTrue(client.backup("monday")["ok"])
    case.assertTrue(client.gc(advance_epoch=True, horizon=4, compact_max_live_ratio=0.5)["ok"])
    client.delete_ref("refs/heads/main", head)
    with case.assertRaises(rocaos.RocaosNotFoundError):
        client.get_ref("refs/heads/main")
    with case.assertRaises(rocaos.RocaosInvalidArgError):
        client.cas_ref("refs/heads/x", "1" * 64)


class RemoteClientTest(unittest.TestCase):
    def test_against_a_mock_server(self) -> None:
        server = ThreadingHTTPServer(("127.0.0.1", 0), _Mock)
        server.objects, server.refs = {}, {}
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        url = f"http://127.0.0.1:{server.server_port}"
        _exercise(self, RemoteClient(url, token="secret", timeout=10))
        with self.assertRaises(rocaos.RocaosRemoteError) as caught:
            RemoteClient(url, token="wrong").metrics()
        self.assertEqual(caught.exception.status, 401)
        with self.assertRaises(rocaos.RocaosRemoteError) as caught:
            RemoteClient(url + "/redirect", token="secret").health()
        self.assertEqual(caught.exception.status, 302)

    def test_unreachable_and_bad_arguments(self) -> None:
        with self.assertRaises(rocaos.RocaosIoError):
            RemoteClient("http://127.0.0.1:1", timeout=5).health()
        for url, token in (("file:///etc", None), ("http://h:1", "a\nb")):
            with self.assertRaises(rocaos.RocaosInvalidArgError):
                RemoteClient(url, token=token)

    @unittest.skipUnless(
        os.environ.get("ROCAOS_BIN"), "set ROCAOS_BIN to the `rocaos` CLI to test a live server"
    )
    def test_against_rocaos_serve(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rocaos_serve_") as tmp:
            root = Path(tmp)
            (root / "token").write_text("secret\n")
            binary = os.environ["ROCAOS_BIN"]
            subprocess.run([binary, "init", str(root / "store")], check=True, capture_output=True)
            server = subprocess.Popen(
                [binary, "serve", str(root / "store"), "--http", "127.0.0.1:0",
                 "--bearer-token-file", str(root / "token"),
                 "--backup-root", str(root / "backups")],
                stderr=subprocess.PIPE,
                text=True,
            )
            try:
                address = server.stderr.readline().split()[-1]
                _exercise(self, RemoteClient(f"http://{address}", token="secret", timeout=30))
            finally:
                server.kill()
                server.communicate()


if __name__ == "__main__":
    unittest.main()
