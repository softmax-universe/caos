"""End-to-end tests of the ``rocaos`` SDK against the real ``librocaos.so``."""

from __future__ import annotations

import ctypes
import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest import mock

import rocaos
from rocaos import HeadStatus, Store, _ffi

ALGOS = ("sha1", "sha256")
GIT = "/usr/bin/git" if os.path.isfile("/usr/bin/git") else shutil.which("git")
AUTHOR = "T <t@example.invalid> 0 +0000"


def framed(kind: str, body: bytes) -> bytes:
    return f"{kind} {len(body)}\0".encode() + body


def commit(tree: str, parent: str | None, message: str) -> bytes:
    parents = f"parent {parent}\n" if parent else ""
    text = f"tree {tree}\n{parents}author {AUTHOR}\ncommitter {AUTHOR}\n\n{message}\n"
    return framed("commit", text.encode())


def snapshot_files(root: Path) -> dict[str, bytes]:
    return {p.name: p.read_bytes() for p in sorted(root.iterdir()) if p.is_file()}


def flip(path: Path, needle: bytes) -> None:
    data = bytearray(path.read_bytes())
    at = data.index(needle) + len(needle) // 2
    data[at] ^= 0x40
    path.write_bytes(data)


def noise(seed: int, size: int = 600) -> bytes:
    """Incompressible bytes, so that they appear verbatim in the slab."""
    return hashlib.shake_128(str(seed).encode()).digest(size)


class Case(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="rocaos_py_")
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.path = self.tmp / "store"

    def open(self, path: Path | None = None, **kwargs) -> Store:
        kwargs.setdefault("sync_every_commit", False)
        store = Store.open(path or self.path, **kwargs)
        self.addCleanup(store.close)
        return store


class ErrorMappingTest(unittest.TestCase):
    def test_post_commit_codes_are_not_plain_io_errors(self) -> None:
        for code, cls in ((-8, rocaos.RocaosPostCommitError), (-9, rocaos.RocaosPoisonedError)):
            error = _ffi.error_for(code, b"committed", "rocaos_commit_batch")
            self.assertIs(type(error), cls)
            self.assertEqual((error.code, str(error)), (code, "committed"))
            self.assertNotIsInstance(error, rocaos.RocaosIoError)


class ObjectAndRefTest(Case):
    def test_objects_refs_and_reopen(self) -> None:
        with Store.open(self.path, max_wal_segment_bytes=8192) as store:
            ids = {}
            for algo in ALGOS:
                raw = framed("blob", b"hello\0world " + algo.encode())
                oid = store.post_object(raw, algo=algo)
                self.assertEqual(oid, hashlib.new(algo, raw).hexdigest())
                self.assertIs(store.head_object(oid), HeadStatus.LIVE)
                got = store.get_object(oid)
                self.assertEqual((got.kind, got.raw, got.data), ("blob", raw, raw.split(b"\0", 1)[1]))
                other = store.post_blob(b"second " + algo.encode(), algo=algo)
                store.cas_ref("refs/keep/a", oid, "")
                with self.assertRaises(rocaos.RocaosCasConflictError):
                    store.cas_ref("refs/keep/a", other, "")
                store.cas_ref("refs/keep/a", other, oid)
                self.assertEqual(store.get_ref("refs/keep/a", algo=algo), other)
                store.cas_ref("refs/keep/b", oid)
                with self.assertRaises(rocaos.RocaosCasConflictError):
                    store.delete_ref("refs/keep/b", other, algo=algo)
                store.delete_ref("refs/keep/b", oid, algo=algo)
                with self.assertRaises(rocaos.RocaosNotFoundError):
                    store.get_ref("refs/keep/b", algo=algo)
                ids[algo] = other
            store.write_index_snapshot()
            store.sync()
        self.assertTrue(store.closed)
        store.close()
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            store.sync()
        with Store.open(self.path) as again:
            self.assertTrue(again.recovery_info().used_index_snapshot)
            for algo, oid in ids.items():
                self.assertEqual(again.get_ref("refs/keep/a", algo=algo), oid)

    def test_errors_carry_library_messages(self) -> None:
        store = self.open()
        cases = [
            (rocaos.RocaosInvalidArgError, -1, lambda: store.post_object(b"nonsense"), None),
            (rocaos.RocaosNotFoundError, -2, lambda: store.get_object("1" * 40),
             "object not found or not live"),
            (rocaos.RocaosMissingDepError, -3, lambda: store.post_object(commit("2" * 40, None, "x")),
             "P2"),
            (rocaos.RocaosMissingDepError, -3, lambda: store.cas_ref("refs/x", "3" * 40),
             "P2 closure violation: ref target missing or reclaimed"),
        ]
        for error, code, call, message in cases:
            with self.subTest(error=error.__name__), self.assertRaises(error) as caught:
                call()
            self.assertEqual(caught.exception.code, code)
            self.assertTrue(str(caught.exception))
            if message:
                self.assertIn(message, str(caught.exception))
        (self.tmp / "file").write_bytes(b"")
        with self.assertRaises(rocaos.RocaosIoError) as caught:
            Store.open(self.tmp / "file")
        self.assertEqual(caught.exception.code, -5)
        with store.reader() as reader, self.assertRaises(rocaos.RocaosNotFoundError) as caught:
            reader.get_object("1" * 64)
        self.assertEqual(str(caught.exception), "object not found or not live")

    def test_arguments_are_not_truncated(self) -> None:
        store = self.open()
        oid = store.post_blob(b"x")
        for call in (
            lambda: store.cas_ref("refs/a\0b", oid),
            lambda: store.get_object(oid[:-1]),
            lambda: store.head_object(oid + "\0"),
            lambda: store.set_commit_horizon(2**32 + 1),
            lambda: store.workspace("w\0x"),
            lambda: store.workspace("w", algo="md5"),
        ):
            with self.assertRaises(rocaos.RocaosInvalidArgError):
                call()

    def test_native_buffers_are_always_freed(self) -> None:
        store = self.open()
        oid = store.post_blob(b"leak check")
        lib = _ffi.load()
        with store.reader() as reader, mock.patch.object(
            lib, "rocaos_free_buffer", wraps=lib.rocaos_free_buffer
        ) as free:
            store.get_object(oid)
            reader.get_object(oid)
            self.assertEqual(free.call_count, 2)
            with mock.patch.object(ctypes, "string_at", side_effect=MemoryError):
                for source in (store, reader):
                    with self.assertRaises(MemoryError):
                        source.get_object(oid)
            self.assertEqual(free.call_count, 4)


class LockAndCorruptionTest(Case):
    def test_second_writer_is_refused(self) -> None:
        store = self.open()
        with self.assertRaises(rocaos.RocaosLockedError) as caught:
            Store.open(self.path)
        self.assertEqual(caught.exception.code, -7)
        self.assertTrue(str(caught.exception))
        script = (
            "import rocaos, sys\n"
            "try: rocaos.Store.open(sys.argv[1])\n"
            "except rocaos.RocaosLockedError: sys.exit(7)\n"
        )
        env = os.environ | {"PYTHONPATH": str(Path(rocaos.__file__).parent.parent)}
        done = subprocess.run([sys.executable, "-B", "-c", script, str(self.path)], env=env)
        self.assertEqual(done.returncode, 7)
        store.close()
        self.open().close()

    def _damaged_store(self, snapshot: bool) -> list[str]:
        store = Store.open(self.path)
        ids = [store.post_blob(noise(i)) for i in range(3)]
        for i, oid in enumerate(ids):
            store.cas_ref(f"refs/keep/{i}", oid)
        store.close(write_snapshot=snapshot)
        flip(self.path / "pack_delta.000001.slab", noise(0))
        return ids

    def test_damaged_byte_found_at_open_changes_nothing(self) -> None:
        self._damaged_store(snapshot=False)
        before = snapshot_files(self.path)
        with self.assertRaises(rocaos.RocaosCorruptionError) as caught:
            Store.open(self.path)
        self.assertEqual(caught.exception.code, -6)
        self.assertTrue(str(caught.exception))
        self.assertEqual(snapshot_files(self.path), before)

    def test_damaged_byte_found_at_read_changes_nothing(self) -> None:
        ids = self._damaged_store(snapshot=True)
        before = snapshot_files(self.path)
        with Store.open(self.path) as store:
            with store.reader() as reader:
                for source in (reader, store):
                    with self.assertRaises(rocaos.RocaosCorruptionError) as caught:
                        source.get_object(ids[0])
                    self.assertIn(ids[0], str(caught.exception))
                self.assertEqual(reader.get_object(ids[1]).data, noise(1))
        self.assertEqual(snapshot_files(self.path), before)

    def test_online_scrub_and_hot_backup(self) -> None:
        backup_dir = self.tmp / "backup"
        with Store.open(self.path, max_segment_bytes=4096) as store:
            ids = [store.post_blob(noise(i, 900)) for i in range(10)]
            store.cas_ref("refs/keep/head", ids[-1])
            with store.reader() as reader:
                clean = reader.scrub()
                self.assertTrue(clean.is_clean)
                self.assertGreaterEqual(clean.records_verified, 10)
            self.assertTrue(rocaos.scrub_dir(self.path).is_clean)
            stats = store.hot_backup(backup_dir)
            self.assertGreaterEqual(stats.files_linked + stats.files_copied, 2)

        self.assertTrue(rocaos.scrub_dir(backup_dir).is_clean)
        with Store.open(backup_dir) as cloned:
            self.assertEqual(cloned.get_object(ids[-1]).data, noise(9, 900))

        flip(self.path / "pack_delta.000001.slab", noise(0, 900))
        before = snapshot_files(self.path)
        dir_report = rocaos.scrub_dir(self.path)
        self.assertFalse(dir_report.is_clean)
        self.assertEqual(dir_report.findings[0].segment_id, 1)
        with Store.open(self.path) as store, store.reader() as reader:
            snap_report = reader.scrub()
            self.assertFalse(snap_report.is_clean)
            self.assertEqual(snap_report.findings[0].segment_id, 1)
        self.assertEqual(snapshot_files(self.path), before)


class MaintenanceTest(Case):
    def test_gc_and_compaction(self) -> None:
        store = self.open(max_segment_bytes=4096, grace_epochs=1)
        ids = [store.post_blob(noise(i, 900)) for i in range(24)]
        store.cas_ref("refs/keep/last", ids[-1])
        for _ in range(3):
            store.advance_epoch()
        self.assertEqual(store.gc_stage1(), 23)
        self.assertIs(store.head_object(ids[0]), HeadStatus.TOMBSTONED)
        for _ in range(3):
            store.advance_epoch()
        self.assertEqual(store.gc_stage2(), 23)
        self.assertIs(store.head_object(ids[0]), HeadStatus.MISSING)
        stats = store.compact_segments(0.9)
        self.assertGreaterEqual(stats.segments_evaluated, stats.segments_compacted)
        self.assertEqual(store.get_object(ids[-1]).data, noise(23, 900))
        self.assertGreaterEqual(store.recovery_info().active_segment_count, 1)

    def test_concurrent_readers_across_commits_and_horizon_gc(self) -> None:
        store = self.open(max_segment_bytes=4096, grace_epochs=1)

        def append(step: int, parent: str | None) -> tuple[str, str, bytes]:
            data = noise(step)
            blob = store.post_blob(data)
            tree = store.checkpoint_tree([("step.bin", "100644", blob)])
            head = store.post_object(commit(tree, parent, f"step {step}"))
            store.cas_ref("refs/heads/main", head, parent or "")
            return head, blob, data

        history = [append(0, None)]
        for step in range(1, 20):
            history.append(append(step, history[-1][0]))

        reader = store.reader()
        self.addCleanup(reader.close)
        done = threading.Event()
        started = threading.Barrier(3, timeout=30)

        def read_old_snapshot() -> int:
            started.wait()
            passes = 0
            while not done.is_set() or passes == 0:
                for head, blob, data in history[:20]:
                    assert reader.head_object(head) is HeadStatus.LIVE
                    assert reader.get_object(blob).data == data
                passes += 1
            return passes

        with ThreadPoolExecutor(max_workers=2) as pool:
            futures = [pool.submit(read_old_snapshot) for _ in range(2)]
            try:
                started.wait()
                store.set_commit_horizon(2)
                for step in range(20, 60):
                    history.append(append(step, history[-1][0]))
                    if step % 5 == 0:
                        for _ in range(3):
                            store.advance_epoch()
                        store.gc_stage1()
                        for _ in range(3):
                            store.advance_epoch()
                        store.gc_stage2()
                        store.compact_segments(0.9)
                        reader.apply_touches()
            finally:
                done.set()
            self.assertTrue(all(f.result(timeout=60) >= 1 for f in futures))

        self.assertEqual(store.get_commit_horizon(), rocaos.CommitHorizon(2, True))
        self.assertIs(store.head_object(history[1][0]), HeadStatus.MISSING)
        with store.reader() as fresh:
            self.assertEqual(fresh.get_object(history[-1][1]).data, history[-1][2])
        store.close()
        # The first snapshot outlives the writer.
        self.assertEqual(reader.get_object(history[0][1]).data, history[0][2])
        reader.close()
        reader.close()
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            reader.head_object(history[0][1])


class WorkspaceTest(Case):
    def test_mount_merge_checkpoint_and_iblt(self) -> None:
        store = self.open()
        for algo in ALGOS:
            with self.subTest(algo=algo):
                self._scenario(store, algo)

    def _scenario(self, store: Store, algo: str) -> None:
        def ws(name: str) -> rocaos.Workspace:
            return store.workspace(f"{algo}-{name}", algo=algo)

        data = ws("data").create()
        shared = data.put_bytes("shared.txt", b"shared")
        for i in range(20):
            data.put_oid(f"part/{i:02}", shared)
        base = ws("base").create().mount("dataset", data)
        base.put_bytes("README", b"base")
        ours = ws("ours").clone_from(base)
        theirs = ws("theirs").clone_from(base)
        self.assertEqual(ours.step_id(), base.step_id())
        ours.put_bytes("ours.py", b"a", mode="100755")
        theirs.put_bytes("theirs.py", b"b")
        theirs.move_mount("dataset", "inputs/dataset")

        merged = ws("merged")
        step = merged.merge_3way(base, ours, theirs)
        self.assertEqual(step, merged.step_id())
        self.assertEqual(step, ws("swapped").merge_3way(base, theirs, ours))

        root = merged.checkpoint()
        self.assertEqual(len(root), 40 if algo == "sha1" else 64)
        tree = store.get_object(root)
        self.assertEqual(tree.kind, "tree")
        for name in (b"README", b"inputs", b"ours.py", b"theirs.py"):
            self.assertIn(name, tree.data)

        # One sketch from the peer is enough to converge.
        replica = ws("replica").clone_from(base)
        result = replica.iblt_reconcile(merged.iblt_encode(64), apply=False)
        self.assertEqual(replica.step_id(), base.step_id())
        self.assertGreater(result.added, 0)
        self.assertEqual(replica.iblt_reconcile(merged.iblt_encode(64)), result)
        self.assertEqual(replica.step_id(), step)
        self.assertEqual(replica.checkpoint(), root)

        with self.assertRaises(rocaos.RocaosCasConflictError):
            replica.iblt_reconcile(data.iblt_encode(1))
        with self.assertRaises(rocaos.RocaosCorruptionError):
            replica.iblt_reconcile(b"RIB1 broken")

        ours.put_bytes("README", b"ours")
        theirs.put_bytes("README", b"theirs")
        with self.assertRaises(rocaos.RocaosCasConflictError) as caught:
            merged.merge_3way(base, ours, theirs)
        self.assertIn("README", str(caught.exception))

        merged.unmount("inputs/dataset")
        merged.delete("ours.py")
        with self.assertRaises(rocaos.RocaosNotFoundError):
            merged.delete("ours.py")
        with self.assertRaises(rocaos.RocaosMissingDepError):
            merged.put_oid("missing", "4" * (40 if algo == "sha1" else 64))

    def test_mounting_50k_files(self) -> None:
        store = self.open()
        data = store.workspace("dataset").create()
        blob = store.post_blob(b"row")
        for i in range(50_000):
            data.put_oid(f"d{i // 500:03}/f{i:05}", blob)

        def fastest_mount(child: rocaos.Workspace) -> float:
            times = []
            for i in range(5):
                branch = store.workspace(f"branch-{child.name}-{i}").create()
                start = time.perf_counter()
                branch.mount("dataset", child)
                times.append(time.perf_counter() - start)
            return min(times)

        self.assertLess(fastest_mount(data), 0.02)
        branch = store.workspace("branch-dataset-0")
        frozen = branch.step_id()
        data.put_bytes("later", b"not seen by the branch")
        self.assertEqual(branch.step_id(), frozen)


@unittest.skipUnless(GIT, "git is not installed")
class PackExportTest(Case):
    def test_git_accepts_exported_pack(self) -> None:
        store = self.open()
        env = os.environ | {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}

        for algo in ALGOS:
            with self.subTest(algo=algo):
                work = store.workspace(f"pack-{algo}", algo=algo).create()
                body = b"".join(b"line %d\n" % i for i in range(400))
                head = None
                for step in range(4):
                    work.put_bytes("dir/big.txt", body + b"edit %d\n" % step)
                    work.put_bytes(f"file{step}", b"new")
                    head = store.post_object(commit(work.checkpoint(), head, f"c{step}"), algo=algo)
                store.cas_ref("refs/heads/main", head)

                repo = self.tmp / f"{algo}.git"

                def git(*args: str) -> str:
                    done = subprocess.run(
                        [GIT, *args], env=env, capture_output=True, text=True, check=False
                    )
                    self.assertEqual(done.returncode, 0, done.stderr)
                    return done.stdout

                git("init", "--bare", "-q", f"--object-format={algo}", str(repo))
                pack = repo / "objects" / "pack" / "pack-rocaos.pack"
                pack.write_bytes(store.export_pack_v2([head]))
                git("--git-dir", str(repo), "index-pack", "--strict", str(pack))
                git("--git-dir", str(repo), "update-ref", "refs/heads/main", head)
                git("--git-dir", str(repo), "fsck", "--full", "--strict")
                log = git("--git-dir", str(repo), "log", "--format=%s", "main")
                self.assertEqual(log.split(), ["c3", "c2", "c1", "c0"])


if __name__ == "__main__":
    unittest.main()
