"""``RemoteClient``: a standard-library HTTP client of a running ``rocaos serve``."""

from __future__ import annotations

import hashlib
import http.client
import json
import os
import urllib.error
import urllib.parse
import urllib.request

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

    def _request(self, method: str, path: str, body: bytes | None = None) -> bytes:
        request = urllib.request.Request(self.url + path, data=body, method=method)
        if self._token is not None:
            request.add_unredirected_header("Authorization", f"Bearer {self._token}")
        try:
            with self._opener.open(request, timeout=self.timeout) as response:
                return response.read()
        except urllib.error.HTTPError as error:
            with error:
                text = error.read(4096).decode("utf-8", "replace").strip()
            message = f"{method} {path.split('?')[0]}: {error.code} {text}"
            cls = _STATUS.get(error.code)
            raise (cls(message) if cls else RocaosRemoteError(message, error.code)) from None
        except (OSError, http.client.HTTPException) as error:
            raise RocaosIoError(f"{method} {self.url}: {error}") from error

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
