"""``RemoteClient``: a standard-library HTTP client of a running ``rocaos serve``."""

from __future__ import annotations

import contextlib
import hashlib
import http.client
import io
import json
import os
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Iterator

from . import _archive, _query, _udiff
from ._ffi import (
    RocaosCasConflictError,
    RocaosCorruptionError,
    RocaosError,
    RocaosInvalidArgError,
    RocaosIoError,
    RocaosMissingDepError,
    RocaosNotFoundError,
)
from .store import GitObject

_HEX = frozenset("0123456789abcdef")


class RocaosRemoteError(RocaosError):
    """A server answer without a more specific error class. ``status`` is the HTTP status."""

    def __init__(self, message: str, status: int) -> None:
        super().__init__(message)
        self.status = status


_STATUS = {
    400: RocaosInvalidArgError,
    404: RocaosNotFoundError,
    409: RocaosCasConflictError,
    410: RocaosNotFoundError,  # tombstoned
    422: RocaosMissingDepError,
}


class _NoRedirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None  # never send the bearer token elsewhere


def _algo_of(oid: str) -> str:
    algo = {40: "sha1", 64: "sha256"}.get(len(oid))
    if algo is None or not _HEX.issuperset(oid):
        raise RocaosInvalidArgError("object id must be 40 or 64 lowercase hex characters")
    return algo


def _sha1_only(*oids: str | None) -> None:
    """The server's ref reads and deletes know SHA-1 refs only."""
    for oid in oids:
        if oid and _algo_of(oid) != "sha1":
            raise RocaosInvalidArgError("rocaos serve manages SHA-1 refs only over HTTP")


class RemoteClient:
    """A client of ``rocaos serve --http``, at ``http://host:port`` (or an HTTPS proxy of it).

    Environment proxies are not used and redirects are not followed. The server has no TLS:
    keep a token on loopback or behind a TLS proxy.
    """

    def __init__(self, url: str, *, token: str | None = None, timeout: float = 60.0) -> None:
        parts = urllib.parse.urlsplit(url)
        if parts.scheme not in ("http", "https") or not parts.netloc or parts.username:
            raise RocaosInvalidArgError("url must be http://host:port")
        if token is not None and (not token or any(c in token for c in "\r\n\0")):
            raise RocaosInvalidArgError("token is empty or contains control characters")
        self.url = url.rstrip("/")
        self.timeout = timeout
        self._token = token
        self._opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirects)

    def __repr__(self) -> str:
        return f"RemoteClient({self.url!r})"

    @contextlib.contextmanager
    def _open(
        self, method: str, path: str, body: bytes | None = None
    ) -> Iterator[http.client.HTTPResponse]:
        request = urllib.request.Request(self.url + path, data=body, method=method)
        if self._token is not None:
            request.add_unredirected_header("Authorization", f"Bearer {self._token}")
        try:
            with self._opener.open(request, timeout=self.timeout) as response:
                yield response
        except urllib.error.HTTPError as error:
            with error:
                text = error.read(4096).decode("utf-8", "replace").strip()
            message = f"{method} {path.split('?')[0]}: {error.code} {text}"
            cls = _STATUS.get(error.code)
            raise (cls(message) if cls else RocaosRemoteError(message, error.code)) from None
        except (OSError, http.client.HTTPException) as error:
            raise RocaosIoError(f"{method} {self.url}: {error}") from error

    def _request(self, method: str, path: str, body: bytes | None = None) -> bytes:
        with self._open(method, path, body) as response:
            return response.read()

    def _json(self, method: str, path: str, fields: dict | None = None) -> dict:
        body = None if fields is None else json.dumps(fields).encode()
        if body is None and method == "POST":
            body = b""
        reply = self._request(method, path, body)
        try:
            value = json.loads(reply)
        except ValueError:
            raise RocaosIoError(f"{path}: the server did not answer with JSON") from None
        if not isinstance(value, dict):
            raise RocaosIoError(f"{path}: the server did not answer with a JSON object")
        return value

    # -- status --------------------------------------------------------------

    def health(self) -> bool:
        return self._json("GET", "/healthz").get("ok") is True

    def stats(self) -> dict:
        """``/admin/stats`` with a token, else the smaller open ``/stats``."""
        return self._json("GET", "/stats" if self._token is None else "/admin/stats")

    def metrics(self) -> str:
        """OpenMetrics text. Needs a token, as do ``scrub``, ``backup`` and ``gc``."""
        return self._request("GET", "/metrics").decode("utf-8")

    # -- objects and refs ----------------------------------------------------

    def get_object(self, oid: str) -> GitObject:
        """Reads an object and verifies its id."""
        algo = _algo_of(oid)
        raw = self._request("GET", f"/object/{oid}")
        if hashlib.new(algo, raw).hexdigest() != oid or b"\0" not in raw:
            raise RocaosCorruptionError(f"the server sent other bytes for object {oid}")
        return GitObject(oid, raw.split(b" ", 1)[0].decode("ascii"), raw)

    def post_object(self, raw: bytes, *, algo: str = "sha1") -> str:
        """Stores a serialized ``<type> <size>\\0<content>`` object and returns its id."""
        if algo not in ("sha1", "sha256"):
            raise RocaosInvalidArgError(f"algo must be 'sha1' or 'sha256', not {algo!r}")
        data = bytes(memoryview(raw))
        oid = self._request("POST", f"/object?format={algo}", data).decode("ascii").strip()
        if oid != hashlib.new(algo, data).hexdigest():
            raise RocaosCorruptionError("the server answered with another object id")
        return oid

    def get_ref(self, name: str) -> str:
        query = urllib.parse.urlencode({"name": name})
        oid = self._request("GET", f"/ref?{query}").decode("ascii").strip()
        _algo_of(oid)
        return oid

    def cas_ref(self, name: str, target: str, expected_old: str | None = None) -> None:
        """As :meth:`Store.cas_ref`, for SHA-1 ids; the target of a branch must be a commit."""
        _sha1_only(target, expected_old)
        fields = {"name": name, "new": target}
        if expected_old is not None:
            fields["old"] = expected_old
        self._request("POST", "/ref", urllib.parse.urlencode(fields).encode())

    def delete_ref(self, name: str, expected_old: str | None = None) -> None:
        """Deleting an absent ref without ``expected_old`` succeeds."""
        _sha1_only(expected_old)
        fields = {"name": name, "new": ""}
        if expected_old is not None:
            fields["old"] = expected_old
        self._request("POST", "/ref", urllib.parse.urlencode(fields).encode())

    # -- queries and archives ------------------------------------------------

    def _getter(self) -> _query.Get:
        cache: dict[str, tuple[str, bytes]] = {}

        def get(oid: str) -> tuple[str, bytes]:
            if found := cache.get(oid):
                return found
            obj = self.get_object(oid)
            if obj.kind != "blob":  # trees and commits are read repeatedly
                cache[oid] = obj.kind, obj.data
            return obj.kind, obj.data

        return get

    def _get_query(self, endpoint: str, fields: dict) -> bytes:
        query = urllib.parse.urlencode(
            {k: v for k, v in fields.items() if v is not None}, errors="surrogateescape"
        )
        return self._request("GET", f"/{endpoint}?{query}")

    def _get_json(self, endpoint: str, fields: dict):
        reply = self._get_query(endpoint, fields)  # its errors are ValueErrors too
        try:
            return json.loads(reply)
        except ValueError:
            raise RocaosIoError(f"/{endpoint}: the server did not answer with JSON") from None

    def log(
        self, ref_or_oid: str = "HEAD", *, max_count: int | None = 50, path: str | None = None
    ) -> list[_query.CommitEntry]:
        """As :meth:`Store.log`. With ``path`` the whole history is fetched and then the trees
        along the path, until ``max_count`` commits are found."""
        _query.log_limit(max_count)
        parts = _query.path_parts(path or "")
        unlimited = parts or max_count is None
        reply = self._get_json(
            "log", {"ref": ref_or_oid, "limit": (1 << 62) if unlimited else max_count}
        )
        commits = [
            _query.CommitEntry(
                c["oid"], c["tree"], tuple(c["parents"]), c["author"], c["committer"],
                c["timestamp"], c["message"], c.get("shallow", False),
            )
            for c in reply
        ]
        if not parts:
            return commits
        trees = {c.oid: c.tree for c in commits}
        return _query.filter_log(self._getter(), iter(commits), trees.get, parts, max_count)

    def blame(
        self,
        path: str,
        ref_or_oid: str = "HEAD",
        *,
        start_line: int = 1,
        end_line: int | None = None,
    ) -> _query.Blame:
        """As :meth:`Store.blame`, by ``GET /blame``. Lines that are not UTF-8 are read again
        from the file's blob; the server replaces such bytes in names and messages."""
        shown = _query.blame_args(path, start_line, end_line)
        fields = {
            "path": path,
            "ref": ref_or_oid,
            "start": None if start_line == 1 else start_line,
            "end": end_line,
        }
        reply = self._get_json("blame", fields)
        exact: list[bytes] = []
        if any("\ufffd" in line for h in reply["hunks"] for line in h["lines"]):
            tree = _query.root_tree(self._getter(), reply["commit"])
            file = self.ls_tree(tree, path=shown)
            # A name that is not UTF-8 is listed altered, but the entry is the only one.
            exact = self.get_object(file[0].oid).data.split(b"\n")
        hunks = tuple(
            _query.BlameHunk(
                h["start"], h["end"], h["original_start"], h["commit"], h["previous_line"],
                tuple(_query.text(line) for line in exact[h["start"] - 1 : h["end"]])
                if exact
                else tuple(h["lines"]),
            )
            for h in reply["hunks"]
        )
        commits = {
            h.commit: _query.BlameCommit(
                *(reply["commits"][h.commit][name] for name in _query.BlameCommit.__slots__)
            )
            for h in hunks
        }
        return _query.Blame(reply["commit"], shown, reply["total_lines"], hunks, commits)

    def ls_tree(
        self,
        ref_or_oid: str = "HEAD",
        *,
        path: str = "",
        recursive: bool = False,
        workspace: str | None = None,
    ) -> list[_query.TreeEntry]:
        """As :meth:`Store.ls_tree`; the server replaces bytes of names that are not UTF-8."""
        fields = self._source(ref_or_oid, workspace)
        reply = self._get_json("tree", fields | {"path": path, "recursive": int(recursive)})
        return [
            _query.TreeEntry(e["path"], e["mode"], e["kind"], e["oid"], e["size"]) for e in reply
        ]

    def _source(self, ref_or_oid: str, workspace: str | None) -> dict:
        if workspace is None:
            return {"ref": ref_or_oid}
        if not isinstance(workspace, str):
            raise TypeError("workspace must be the name of a workspace on the server")
        if ref_or_oid != "HEAD":
            raise RocaosInvalidArgError("give only one of ref_or_oid and workspace")
        return {"workspace": workspace}

    def diff(
        self,
        a_ref: str,
        b_ref: str | None = None,
        *,
        workspace: str | None = None,
        context_lines: int = 3,
        path_prefix: str = "",
    ) -> str:
        """As :meth:`Store.diff`. The server compares the trees; a ``context_lines`` other than
        3 is rendered here from the changed blobs."""
        context = _query.check_context(context_lines)
        if b_ref is not None and workspace is not None:
            raise RocaosInvalidArgError("give only one of b_ref and workspace")
        head = self._source(b_ref or "HEAD", workspace)
        fields = {"base": a_ref, "path": path_prefix}
        fields["head_workspace" if workspace is not None else "head"] = next(iter(head.values()))
        if context == 3:
            return _query.text(self._get_query("diff", fields))
        reply = self._get_json("diff", fields | {"format": "json", "stat": 1})
        blob = _query.blob_of(self._getter())

        def side(file: dict, which: str) -> tuple[int, str] | None:
            oid = file[f"{which}_oid"]
            return None if oid is None else (int(file[f"{which}_mode"], 8), oid)

        return _query.text(
            b"".join(
                _udiff.patch(
                    _query.raw(f["path"]), side(f, "old"), side(f, "new"), blob, context
                )
                for f in reply["files"]
            )
        )

    def grep(
        self,
        pattern: str,
        ref_or_oid: str = "HEAD",
        *,
        workspace: str | None = None,
        fixed: bool = False,
        ignore_case: bool = False,
        path_prefix: str = "",
        max_count: int | None = None,
    ) -> list[_query.GrepMatch]:
        """As :meth:`Store.grep`. A ``fixed`` pattern is searched by ``GET /grep``. A regular
        expression, or a search whose server answer is cut (2000 lines or 10 seconds), is run
        here with :mod:`re` over the tree listing, fetching each distinct blob once.
        """
        compiled = _query.matcher(pattern, fixed, ignore_case)
        _query.log_limit(max_count)
        source = self._source(ref_or_oid, workspace)
        prefix = _query.grep_prefix(path_prefix)
        if fixed:
            found = self._grep_server(pattern, source, prefix, ignore_case, max_count)
            if found is not None:
                return found
        return self._grep_here(compiled, source, prefix, max_count)

    def _grep_server(
        self, pattern: str, source: dict, prefix: str, ignore_case: bool, max_count: int | None
    ) -> list[_query.GrepMatch] | None:
        """A fixed-string search by ``GET /grep``, or ``None`` if its answer is cut."""
        fields = {"q": pattern, "path": prefix, "fixed": 1, "i": int(ignore_case), "limit": 2000}
        reply = self._get_json("grep", source | fields)
        if reply["truncated"]:
            return None
        out: list[_query.GrepMatch] = []
        counts: dict[str, int] = {}
        blobs: dict[str, list[bytes]] = {}
        for match in reply["matches"]:
            path, line = match["path"], match["text"]
            counts[path] = counts.get(path, 0) + 1
            if max_count is not None and counts[path] > max_count:
                continue
            # A long or non-UTF-8 line is not whole in the reply.
            if match.get("text_truncated") or "\ufffd" in line:
                oid = match["oid"]
                if oid not in blobs:
                    blobs[oid] = self.get_object(oid).data.split(b"\n")
                line = _query.text(blobs[oid][match["line"] - 1])
            out.append(_query.GrepMatch(path, match["line"], line))
        return out

    def _grep_here(
        self, pattern, source: dict, prefix: str, max_count: int | None
    ) -> list[_query.GrepMatch]:
        files = self._get_json("tree", source | {"recursive": 1})
        scanned: dict[str, list[tuple[int, str]]] = {}
        out: list[_query.GrepMatch] = []
        for entry in files:
            path, oid = entry["path"], entry["oid"]
            if not entry["mode"].startswith("100"):
                continue
            if prefix and path != prefix and not path.startswith(prefix + "/"):
                continue
            if oid not in scanned:
                scanned[oid] = _query.scan(pattern, self.get_object(oid).data, max_count)
            out.extend(_query.GrepMatch(path, n, line) for n, line in scanned[oid])
        return out

    def archive_bytes(
        self,
        ref_or_oid: str = "HEAD",
        *,
        workspace: str | None = None,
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
        workspace: str | None = None,
        fmt: str = "tar.gz",
        prefix: str = "",
    ) -> None:
        """Streams ``GET /archive`` to a path or binary file. A cut stream raises
        :class:`~rocaos.RocaosIoError` and leaves no file at a new path."""
        prefix = _archive.check_options(fmt, prefix)
        fields = self._source(ref_or_oid, workspace) | {"format": fmt, "prefix": prefix}
        path = "/archive?" + urllib.parse.urlencode(fields, errors="surrogateescape")

        def produce(out) -> None:
            with self._open("GET", path) as response:
                while chunk := response.read(1 << 16):
                    out.write(chunk)

        _archive.write_to(dest, produce)

    # -- administration ------------------------------------------------------

    def scrub(self) -> dict:
        """Scrubs the live store; ``result["ok"]`` is false if damage was found."""
        return self._json("POST", "/admin/scrub")

    def backup(self, dst_dir: str | os.PathLike[str]) -> dict:
        """Hot backup into ``dst_dir`` below the server's ``--backup-root``, which is then
        scrubbed; check ``result["ok"]``."""
        return self._json("POST", "/admin/backup", {"dst_dir": os.fsdecode(dst_dir)})

    def gc(
        self,
        *,
        advance_epoch: bool = False,
        horizon: int | None = None,
        compact_max_live_ratio: float | None = None,
    ) -> dict:
        fields: dict = {"advance_epoch": advance_epoch}
        if horizon is not None:
            fields["horizon"] = horizon
        if compact_max_live_ratio is not None:
            fields["compact_max_live_ratio"] = compact_max_live_ratio
        return self._json("POST", "/admin/gc", fields)
