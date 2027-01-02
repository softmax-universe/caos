"""Parsing of Git object bodies, shared by the directory and repository helpers."""

from __future__ import annotations

from ._ffi import RocaosCorruptionError


def tree_entries(body: bytes, raw_len: int) -> list[tuple[str, bytes, str]]:
    """``(mode, name, oid)`` of each entry of a tree body; ``raw_len`` is 20 or 32."""
    entries = []
    at = 0
    while at < len(body):
        space = body.find(b" ", at)
        nul = body.find(b"\0", space + 1)
        end = nul + 1 + raw_len
        if space < 0 or nul < 0 or end > len(body):
            raise RocaosCorruptionError("malformed tree object")
        mode = body[at:space].decode("ascii", "replace")
        entries.append((mode, body[space + 1 : nul], body[nul + 1 : end].hex()))
        at = end
    return entries


def headers(body: bytes, key: bytes) -> list[str]:
    """The values of the ``key`` header lines of a commit or tag body."""
    head = body.split(b"\n\n", 1)[0]
    prefix = key + b" "
    return [
        line[len(prefix) :].decode("ascii", "replace")
        for line in head.split(b"\n")
        if line.startswith(prefix)
    ]


def header(body: bytes, key: bytes) -> str:
    values = headers(body, key)
    if not values:
        raise RocaosCorruptionError(f"object without a {key.decode()!r} header")
    return values[0]
