"""Unified patches as ``rocaos diff`` (``rust/rocaos-cli/src/diff.rs``) writes them, byte for byte:
Myers' linear-space shortest edit, then Git's change compaction without the indent heuristic."""

from __future__ import annotations

from collections.abc import Callable

# Above this many edits a region is shown as replaced as a whole.
_MAX_EDITS = 4096

# Mode and object id of one side of a change.
type Side = tuple[int, str] | None


def _middle(a: list[int], b: list[int]) -> tuple[int, int] | None:
    """A middle point of a shortest edit of ``a`` into ``b``; ``None`` above ``_MAX_EDITS``."""
    n, m = len(a), len(b)
    delta = n - m
    odd = delta % 2 != 0
    limit = min((n + m + 1) // 2, _MAX_EDITS)
    off = limit + 1
    fwd = [0] * (2 * off + 1)
    bwd = fwd.copy()
    for d in range(limit + 1):
        for k in range(-d, d + 1, 2):
            i = k + off
            down = k == -d or (k != d and fwd[i - 1] < fwd[i + 1])
            x = fwd[i + 1] if down else fwd[i - 1] + 1
            y = x - k
            while x < n and y < m and a[x] == b[y]:
                x += 1
                y += 1
            fwd[i] = x
            c = delta - k
            if odd and abs(c) < d and x + bwd[c + off] >= n and y <= m and x <= n:
                return x, y
        for k in range(-d, d + 1, 2):
            i = k + off
            down = k == -d or (k != d and bwd[i - 1] < bwd[i + 1])
            x = bwd[i + 1] if down else bwd[i - 1] + 1
            y = x - k
            while x < n and y < m and a[n - 1 - x] == b[m - 1 - y]:
                x += 1
                y += 1
            bwd[i] = x
            c = delta - k
            if not odd and abs(c) <= d and x + fwd[c + off] >= n and y <= m and x <= n:
                return n - x, m - y
    return None


def _compare(a: list[int], b: list[int], ca: list[bool], cb: list[bool]) -> None:
    """Marks the lines of ``a`` that are deleted and of ``b`` that are inserted."""
    stack = [(0, len(a), 0, len(b))]
    while stack:
        i0, i1, j0, j1 = stack.pop()
        while i0 < i1 and j0 < j1 and a[i0] == b[j0]:
            i0 += 1
            j0 += 1
        while i0 < i1 and j0 < j1 and a[i1 - 1] == b[j1 - 1]:
            i1 -= 1
            j1 -= 1
        n, m = i1 - i0, j1 - j0
        split = _middle(a[i0:i1], b[j0:j1]) if n and m else None
        if split is None or split in ((0, 0), (n, m)):
            ca[i0:i1] = [True] * n
            cb[j0:j1] = [True] * m
        else:
            x, y = split
            stack.append((i0, i0 + x, j0, j0 + y))
            stack.append((i0 + x, i1, j0 + y, j1))


class _Group:
    """A run of changed lines, possibly empty, between two unchanged ones."""

    def __init__(self, changed: list[bool]) -> None:
        self.start = 0
        self.end = 0
        self._extend(changed)

    def _extend(self, changed: list[bool]) -> None:
        while self.end < len(changed) and changed[self.end]:
            self.end += 1

    def next(self, changed: list[bool]) -> bool:
        if self.end == len(changed):
            return False
        self.start = self.end = self.end + 1
        self._extend(changed)
        return True

    def previous(self, changed: list[bool]) -> None:
        if self.start == 0:
            return
        self.end = self.start = self.start - 1
        while self.start > 0 and changed[self.start - 1]:
            self.start -= 1

    def slide_up(self, lines: list[int], changed: list[bool]) -> bool:
        if self.start == 0 or lines[self.start - 1] != lines[self.end - 1]:
            return False
        self.start -= 1
        self.end -= 1
        changed[self.start] = True
        changed[self.end] = False
        while self.start > 0 and changed[self.start - 1]:
            self.start -= 1
        return True

    def slide_down(self, lines: list[int], changed: list[bool]) -> bool:
        if self.end == len(lines) or lines[self.start] != lines[self.end]:
            return False
        changed[self.start] = False
        changed[self.end] = True
        self.start += 1
        self.end += 1
        self._extend(changed)
        return True


def _compact(lines: list[int], changed: list[bool], other: list[bool]) -> None:
    """Moves ambiguous changes to where Git puts them (``xdl_change_compact``)."""
    g, o = _Group(changed), _Group(other)
    while True:
        if g.end != g.start:
            while True:
                size = g.end - g.start
                while g.slide_up(lines, changed):
                    o.previous(other)
                matching = g.end if o.end > o.start else None
                while g.slide_down(lines, changed):
                    o.next(other)
                    if o.end > o.start:
                        matching = g.end
                if size == g.end - g.start:
                    break
            if matching is not None and matching != g.end:
                while o.end == o.start and g.slide_up(lines, changed):
                    o.previous(other)
        if not g.next(changed):
            return
        o.next(other)


def lines(data: bytes) -> list[bytes]:
    """Lines with their ``\\n``; the last one may have none."""
    parts = data.split(b"\n")
    last = parts.pop()
    lines = [part + b"\n" for part in parts]
    return [*lines, last] if last else lines


def _range(start: int, length: int) -> str:
    if length == 0:
        return f"{start},0"
    return f"{start + 1}" if length == 1 else f"{start + 1},{length}"


def _changed(a: list[bytes], b: list[bytes]) -> tuple[list[bool], list[bool]]:
    """Which lines of ``a`` are deleted and which of ``b`` are inserted."""
    ids: dict[bytes, int] = {}
    ia = [ids.setdefault(line, len(ids)) for line in a]
    ib = [ids.setdefault(line, len(ids)) for line in b]
    ca, cb = [False] * len(a), [False] * len(b)
    _compare(ia, ib, ca, cb)
    _compact(ia, ca, cb)
    _compact(ib, cb, ca)
    return ca, cb


def line_map(old: list[bytes], new: list[bytes]) -> list[int | None]:
    """For each line of ``new``, the index of the line of ``old`` it was kept from."""
    deleted, inserted = _changed(old, new)
    kept = (i for i, gone in enumerate(deleted) if not gone)
    return [None if added else next(kept) for added in inserted]


def hunks(old: bytes, new: bytes, context: int) -> bytes:
    a, b = lines(old), lines(new)
    ca, cb = _changed(a, b)
    changes: list[tuple[int, int, int, int]] = []  # old start, old end, new start, new end
    i = j = 0
    while i < len(a) or j < len(b):
        if not (i < len(a) and ca[i]) and not (j < len(b) and cb[j]):
            i += 1
            j += 1
            continue
        si, sj = i, j
        while i < len(a) and ca[i]:
            i += 1
        while j < len(b) and cb[j]:
            j += 1
        changes.append((si, i, sj, j))

    out = bytearray()

    def put(mark: bytes, lines: list[bytes]) -> None:
        for line in lines:
            out.extend(mark)
            out.extend(line)
            if not line.endswith(b"\n"):
                out.extend(b"\n\\ No newline at end of file\n")

    at = 0
    while at < len(changes):
        end = at + 1
        while end < len(changes) and changes[end][0] - changes[end - 1][1] <= 2 * context:
            end += 1
        first, last = changes[at], changes[end - 1]
        before = min(first[0], context)
        after = min(len(a) - last[1], context)
        i0, i1 = first[0] - before, last[1] + after
        j0, j1 = first[2] - before, last[3] + after
        out.extend(f"@@ -{_range(i0, i1 - i0)} +{_range(j0, j1 - j0)} @@\n".encode())
        i = i0
        for si, ei, sj, ej in changes[at:end]:
            put(b" ", a[i:si])
            put(b"-", a[si:ei])
            put(b"+", b[sj:ej])
            i = ei
        put(b" ", a[i:i1])
        at = end
    return bytes(out)


def quote_path(prefix: bytes, path: bytes) -> bytes:
    """A path as Git prints it: quoted only if it has control characters, ``"`` or ``\\``."""
    special = {34: b'\\"', 92: b"\\\\", 10: b"\\n", 9: b"\\t", 13: b"\\r"}

    def odd(c: int) -> bool:
        return c < 32 or c == 127 or c in (34, 92)

    plain = prefix + path
    if not any(odd(c) for c in path):
        return plain
    return b'"%s"' % b"".join(
        special.get(c) or (b"\\%03o" % c if odd(c) else bytes((c,))) for c in plain
    )


def _section(
    path: bytes, old: Side, new: Side, content: Callable[[Side], bytes], context: int
) -> bytes:
    """One ``diff --git`` section."""
    a, b = quote_path(b"a/", path), quote_path(b"b/", path)
    out = bytearray(b"diff --git %s %s\n" % (a, b))
    if old is None:
        out += b"new file mode %06o\n" % new[0]
    elif new is None:
        out += b"deleted file mode %06o\n" % old[0]
    elif old[0] != new[0]:
        out += b"old mode %06o\nnew mode %06o\n" % (old[0], new[0])
    if old and new and old[1] == new[1]:
        return bytes(out)
    short = [side[1][:7] if side else "0000000" for side in (old, new)]
    mode = f" {old[0]:06o}" if old and new and old[0] == new[0] else ""
    out += f"index {short[0]}..{short[1]}{mode}\n".encode()
    before, after = content(old), content(new)
    a = a if old else b"/dev/null"
    b = b if new else b"/dev/null"
    if 0 in before[:8000] or 0 in after[:8000]:
        out += b"Binary files %s and %s differ\n" % (a, b)
        return bytes(out)
    body = hunks(before, after, context)
    if body:
        for mark, name in ((b"--- ", a), (b"+++ ", b)):
            # Git ends a name with a space in it by a tab, so that `patch` sees where.
            out += mark + name + (b"\t\n" if b" " in name else b"\n")
        out += body
    return bytes(out)


def patch(
    path: bytes, old: Side, new: Side, blob: Callable[[str], bytes], context: int
) -> bytes:
    """The patch of one changed file, symlink or gitlink."""

    def content(side: Side) -> bytes:
        if side is None:
            return b""
        if side[0] & 0o170000 == 0o160000:
            return f"Subproject commit {side[1]}\n".encode()
        return blob(side[1])

    # A file that becomes a symlink or gitlink is removed and made anew.
    if old and new and old[0] & 0o170000 != new[0] & 0o170000:
        return _section(path, old, None, content, context) + _section(
            path, None, new, content, context
        )
    return _section(path, old, new, content, context)
