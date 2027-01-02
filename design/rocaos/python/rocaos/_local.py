"""The query and archive methods of ``Store`` and ``Reader``."""

from __future__ import annotations

import contextlib
import io
import itertools
import threading
from typing import TYPE_CHECKING

from . import _archive, _query, gitrepo
from ._ffi import RocaosInvalidArgError, RocaosNotFoundError

if TYPE_CHECKING:
    from .store import Store, Workspace

_ALGOS = ("sha1", "sha256")
_HEX = frozenset("0123456789abcdefABCDEF")


def _head_ref(store: Store, catalog: gitrepo._Catalog, algo: str) -> str | None:
    """The recorded head, else ``main``, ``master`` or the first branch, as the CLI."""
    branches = [n for n in catalog.refs(store, algo) if n.startswith("refs/heads/")]
    for name in (catalog.head, "refs/heads/main", "refs/heads/master"):
        if name in branches:
            return name
    if branches:
        return branches[0]
    for name in ("refs/heads/main", "refs/heads/master"):  # set with cas_ref alone
        with contextlib.suppress(RocaosNotFoundError):
            store.get_ref(name, algo=algo)
            return name
    return None


def _resolve(store: Store, name: str) -> str:
    """A full object id, ``HEAD``, a ref, tag or branch; SHA-1 refs before SHA-256 ones."""
    if len(name) in (40, 64) and _HEX.issuperset(name):
        return name.lower()
    with store._lock:
        for algo in _ALGOS:
            catalog = gitrepo._Catalog.load(store, algo)
            if name == "HEAD":
                head = _head_ref(store, catalog, algo)
                candidates = [head] if head else []
            else:
                candidates = [name, f"refs/{name}", f"refs/tags/{name}", f"refs/heads/{name}"]
            for full in filter(gitrepo._valid_ref_name, candidates):
                with contextlib.suppress(RocaosNotFoundError):
                    oid = store.get_ref(full, algo=algo)
                    return next((t for t, b in catalog.tags.items() if b == oid), oid)
    raise RocaosNotFoundError(f"ref not found: {name}")


class LocalQueries:
    """``log``, ``blame``, ``ls_tree``, ``diff``, ``grep`` and archives, without a checkout."""

    __slots__ = ()

    def _queries(self) -> contextlib.AbstractContextManager[Store]:
        """The store that resolves names, held as long as a query needs."""
        raise NotImplementedError

    def _workspace_tree(self, store: Store, workspace: Workspace | str) -> str:
        raise NotImplementedError

    def _get(self, store: Store) -> _query.Get:
        """``get(oid) -> (kind, body)`` with annotated tags, which are stored as blobs."""
        tags: dict[str, str] = {}
        if not store.closed:
            for algo in _ALGOS:
                tags |= gitrepo._Catalog.load(store, algo).tags

        def get(oid: str) -> tuple[str, bytes]:
            if blob := tags.get(oid):
                return "tag", self.get_object(blob).data
            found = self.get_object(oid)
            return found.kind, found.data

        return get

    def _tree_of(
        self, store: Store, get: _query.Get, ref_or_oid: str, workspace: Workspace | str | None
    ) -> str:
        if workspace is None:
            return _query.root_tree(get, _resolve(store, ref_or_oid))
        if ref_or_oid != "HEAD":
            raise RocaosInvalidArgError("give only one of ref_or_oid and workspace")
        return self._workspace_tree(store, workspace)

    def log(
        self, ref_or_oid: str = "HEAD", *, max_count: int | None = 50, path: str | None = None
    ) -> list[_query.CommitEntry]:
        """History newest first. With ``path``, only commits that changed that file or
        directory. ``None`` as ``max_count`` is unlimited."""
        _query.log_limit(max_count)
        with self._queries() as store:
            get = self._get(store)
            shallow = store.closed or store.get_commit_horizon().shallow
            commits = _query.history(get, _resolve(store, ref_or_oid), shallow)
            parts = _query.path_parts(path or "")
            if not parts:
                return list(itertools.islice(commits, max_count))

            def tree_of(parent: str) -> str | None:
                try:
                    return _query.root_tree(get, parent)
                except RocaosNotFoundError:
                    return None

            return _query.filter_log(get, commits, tree_of, parts, max_count)

    def blame(
        self,
        path: str,
        ref_or_oid: str = "HEAD",
        *,
        start_line: int = 1,
        end_line: int | None = None,
    ) -> _query.Blame:
        """The commit that brought in each line of the file ``path``, as ``rocaos blame``.
        ``start_line`` and ``end_line`` count from 1 and are included."""
        _query.blame_args(path, start_line, end_line)
        with self._queries() as store:
            get = self._get(store)
            shallow = store.closed or store.get_commit_horizon().shallow
            start = _resolve(store, ref_or_oid)
            return _query.blame(get, start, path, shallow, start_line, end_line)

    def ls_tree(
        self,
        ref_or_oid: str = "HEAD",
        *,
        path: str = "",
        recursive: bool = False,
        workspace: Workspace | str | None = None,
    ) -> list[_query.TreeEntry]:
        with self._queries() as store:
            get = self._get(store)
            tree = self._tree_of(store, get, ref_or_oid, workspace)
            return _query.ls_tree(get, tree, path, recursive)

    def diff(
        self,
        a_ref: str,
        b_ref: str | None = None,
        *,
        workspace: Workspace | str | None = None,
        context_lines: int = 3,
        path_prefix: str = "",
    ) -> str:
        """The unified diff from ``a_ref`` to ``b_ref`` (default ``HEAD``) or to ``workspace``."""
        context = _query.check_context(context_lines)
        if b_ref is not None and workspace is not None:
            raise RocaosInvalidArgError("give only one of b_ref and workspace")
        with self._queries() as store:
            get = self._get(store)
            old = self._tree_of(store, get, a_ref, None)
            new = self._tree_of(store, get, b_ref or "HEAD", workspace)
            return _query.diff(get, old, new, context, path_prefix)

    def grep(
        self,
        pattern: str,
        ref_or_oid: str = "HEAD",
        *,
        workspace: Workspace | str | None = None,
        fixed: bool = False,
        ignore_case: bool = False,
        path_prefix: str = "",
        max_count: int | None = None,
    ) -> list[_query.GrepMatch]:
        """Matching lines of the regular, non-binary files. ``pattern`` is a :mod:`re` pattern
        over bytes unless ``fixed``; ``max_count`` limits the matches of each file."""
        compiled = _query.matcher(pattern, fixed, ignore_case)
        _query.log_limit(max_count)
        with self._queries() as store:
            get = self._get(store)
            tree = self._tree_of(store, get, ref_or_oid, workspace)
            return _query.grep(get, tree, compiled, path_prefix, max_count)

    def archive_bytes(
        self,
        ref_or_oid: str = "HEAD",
        *,
        workspace: Workspace | str | None = None,
        fmt: str = "tar.gz",
        prefix: str = "",
    ) -> bytes:
        out = io.BytesIO()
        self.write_archive(out, ref_or_oid, workspace=workspace, fmt=fmt, prefix=prefix)
        return out.getvalue()

    def write_archive(
        self,
        dest,
        ref_or_oid: str = "HEAD",
        *,
        workspace: Workspace | str | None = None,
        fmt: str = "tar.gz",
        prefix: str = "",
    ) -> None:
        """Streams a reproducible ``tar`` or ``tar.gz`` of a tree to a path or binary file."""
        prefix = _archive.check_options(fmt, prefix)
        with self._queries() as store:
            get = self._get(store)
            tree = self._tree_of(store, get, ref_or_oid, workspace)
            _archive.write_to(dest, lambda out: _archive.write(get, tree, prefix, fmt, out))


class SnapshotRefs:
    """Ref and horizon metadata captured under the writer lock with a native reader."""

    closed = False

    def __init__(self, store):
        self._lock = threading.RLock()
        self._refs = {}
        self._catalogs = {}
        self._horizon = store.get_commit_horizon()
        for algo in _ALGOS:
            catalog = gitrepo._Catalog.load(store, algo)
            # Keep the catalog blob and tag indirection as of this snapshot too.
            for name in {"refs/rocaos/catalog", "refs/heads/main", "refs/heads/master",
                         *catalog.names}:
                try:
                    self._refs[algo, name] = store.get_ref(name, algo=algo)
                except RocaosNotFoundError:
                    pass
            try:
                oid = self._refs[algo, "refs/rocaos/catalog"]
                self._catalogs[oid] = store.get_object(oid)
            except KeyError:
                pass

    def get_ref(self, name, *, algo="sha1"):
        try:
            return self._refs[algo, name]
        except KeyError:
            raise RocaosNotFoundError(f"ref not found: {name}") from None

    def get_object(self, oid):
        return self._catalogs[oid]

    def get_commit_horizon(self):
        return self._horizon
