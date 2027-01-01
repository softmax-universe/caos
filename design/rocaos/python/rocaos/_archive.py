"""The ``ustar``/PAX stream of ``rocaos archive`` (``rust/rocaos-cli/src/archive.rs``), byte for
byte, written straight from objects. The gzip wrapper is the standard library's."""

from __future__ import annotations

import contextlib
import os
import secrets
import stat
import zlib
from collections.abc import Callable
from typing import BinaryIO

from ._ffi import RocaosCorruptionError, RocaosInvalidArgError
from ._gitobj import tree_entries

_BLOCK = 512
_RECORD = 20 * _BLOCK
_NAME = 100
_MAX_DEPTH = 2048


def check_options(fmt: str, prefix: str) -> str:
    """``prefix`` as a directory inside the archive: empty, or relative and ending in ``/``."""
    if fmt not in ("tar", "tar.gz"):
        raise RocaosInvalidArgError(f"format is tar or tar.gz, not {fmt!r}")
    if not prefix:
        return ""
    directory = prefix.removesuffix("/")
    if "\0" in directory or any(p in ("", ".", "..") for p in directory.split("/")):
        raise RocaosInvalidArgError(f"prefix must be a relative directory: {prefix!r}")
    return directory + "/"


def write_to(dest, produce: Callable[[BinaryIO], None]) -> None:
    """Calls ``produce`` with ``dest`` if it is a binary file object. A path is written aside and
    renamed, so that a failure leaves no half an archive under that name."""
    if hasattr(dest, "write"):
        produce(dest)
        return
    path = os.fsdecode(dest)
    try:
        special = not stat.S_ISREG(os.stat(path).st_mode)
    except FileNotFoundError:
        special = False
    if special:  # a pipe or device
        with open(path, "wb") as out:
            produce(out)
        return
    partial = f"{path}.partial-{secrets.token_hex(8)}"
    try:
        with open(partial, "xb") as out:
            produce(out)
        os.replace(partial, path)
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(partial)


def _entries(get, tree: str) -> list[tuple[bytes, int, str]]:
    """``(name, mode, oid)`` in output order, a directory's name ending in ``/``."""
    kind, body = get(tree)
    if kind != "tree":
        raise RocaosCorruptionError(f"{tree} is not a tree")
    seen: set[bytes] = set()
    out = []
    for text, name, oid in tree_entries(body, len(tree) // 2):
        if name in (b"", b".", b"..") or b"/" in name or name.lower() == b".git" or name in seen:
            raise RocaosCorruptionError(f"unsafe or repeated name {name!r} in {tree}")
        seen.add(name)
        try:
            mode = int(text, 8)
        except ValueError:
            raise RocaosCorruptionError(f"bad file mode in {tree}") from None
        match mode & 0o170000:
            case 0o040000:
                name += b"/"
            case 0o100000 | 0o120000:
                pass
            case 0o160000:  # a commit of another repository
                continue
            case _:
                raise RocaosCorruptionError(f"unknown file mode {mode:o} in {tree}")
        out.append((name, mode, oid))
    out.sort()
    return out


def _header(name: bytes, kind: bytes, mode: int, link: bytes, size: int) -> bytes:
    header = bytearray(_BLOCK)

    def put(at: int, value: bytes) -> None:
        header[at : at + len(value)] = value

    put(0, name[:_NAME])
    put(100, b"%07o" % mode)
    put(108, b"0000000")  # uid
    put(116, b"0000000")  # gid
    put(124, b"%011o" % size)
    put(136, b"00000000000")  # mtime
    put(148, b" " * 8)  # the checksum counts as spaces
    put(156, kind)
    put(157, link[:_NAME])
    put(257, b"ustar\x0000")
    put(329, b"0000000")  # devmajor
    put(337, b"0000000")  # devminor
    put(148, b"%06o\0 " % sum(header))
    return bytes(header)


def _pax_record(key: bytes, value: bytes) -> bytes:
    """``<length> <key>=<value>\\n``, where the length counts its own digits."""
    rest = len(key) + len(value) + 3
    length = rest
    while length != rest + len(str(length)):
        length = rest + len(str(length))
    return b"%d %s=%s\n" % (length, key, value)


class _Tar:
    def __init__(self, write: Callable[[bytes], None]) -> None:
        self.write = write
        self.written = 0

    def put(self, data: bytes) -> None:
        self.written += len(data)
        self.write(data)

    def pad(self, unit: int) -> None:
        self.put(bytes(-self.written % unit))

    def entry(
        self, path: bytes, kind: bytes, mode: int, oid: str, link: bytes = b"", data: bytes = b""
    ) -> None:
        pax = b""
        if len(path) > _NAME:
            pax += _pax_record(b"path", path)
        if len(link) > _NAME:
            pax += _pax_record(b"linkpath", link)
        if pax:
            self.put(_header(f"{oid}.paxheader".encode(), b"x", 0o644, b"", len(pax)))
            self.put(pax)
            self.pad(_BLOCK)
        self.put(_header(path, kind, mode, link, len(data)))
        self.put(data)
        self.pad(_BLOCK)


def _write_tar(get, tree: str, prefix: bytes, write: Callable[[bytes], None]) -> None:
    tar = _Tar(write)
    top = _entries(get, tree)
    if prefix:
        tar.entry(prefix, b"5", 0o755, tree)
    # Depth first over sorted trees is the order of the full paths.
    stack = [(prefix, iter(top))]
    while stack:
        base, rest = stack[-1]
        entry = next(rest, None)
        if entry is None:
            stack.pop()
            continue
        name, mode, oid = entry
        path = base + name
        if mode & 0o170000 == 0o040000:
            if len(stack) >= _MAX_DEPTH:
                raise RocaosInvalidArgError("tree is nested too deeply")
            tar.entry(path, b"5", 0o755, oid)
            stack.append((path, iter(_entries(get, oid))))
            continue
        kind, body = get(oid)
        if kind != "blob":
            raise RocaosCorruptionError(f"{oid} is not a blob")
        if mode & 0o170000 == 0o120000:
            if not body or 0 in body:
                raise RocaosCorruptionError(f"bad symlink target in {oid}")
            tar.entry(path, b"2", 0o777, oid, link=body)
        else:
            tar.entry(path, b"0", 0o755 if mode & 0o100 else 0o644, oid, data=body)
    tar.put(bytes(2 * _BLOCK))
    tar.pad(_RECORD)


def write(get, tree: str, prefix: str, fmt: str, out: BinaryIO) -> None:
    """Streams ``tree`` to ``out``. ``get(oid)`` is ``(kind, body)``."""

    def emit(data: bytes) -> None:
        view = memoryview(data)
        while view:  # a raw file may take less than it is given
            written = out.write(view)
            if written is None:
                return
            view = view[written:]

    name = os.fsencode(prefix)
    if fmt == "tar":
        _write_tar(get, tree, name, emit)
        return
    # wbits 31: one gzip member without a file name and with a zero time.
    gzip = zlib.compressobj(6, zlib.DEFLATED, 31)
    _write_tar(get, tree, name, lambda data: emit(gzip.compress(data)))
    emit(gzip.flush())
