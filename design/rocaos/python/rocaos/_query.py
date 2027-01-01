"""History, blame, listings, diffs and search over Git objects, shared by the local and remote clients.

Every function takes ``get(oid) -> (kind, body)``; nothing is checked out.
"""

from __future__ import annotations

import heapq
import re
from collections.abc import Callable, Iterator
from dataclasses import dataclass

from . import _udiff
from ._ffi import RocaosCorruptionError, RocaosInvalidArgError, RocaosNotFoundError
from ._gitobj import header, tree_entries

_MAX_DEPTH = 900  # below Python's recursion limit
_BINARY_PROBE = 8 << 10

type Get = Callable[[str], tuple[str, bytes]]


@dataclass(frozen=True, slots=True)
class CommitEntry:
    oid: str
    tree: str
    parents: tuple[str, ...]
    author: str
    committer: str
    timestamp: int
    """Committer time, seconds since the epoch."""
    message: str
    shallow: bool = False
    """A parent was pruned by the commit horizon, so history stops here on that side."""


@dataclass(frozen=True, slots=True)
class TreeEntry:
    path: str
    mode: str
    """Six octal digits, for example ``"100644"`` or ``"040000"``."""
    kind: str
    """``"blob"``, ``"tree"`` or ``"commit"`` (a gitlink)."""
    oid: str
    size: int | None
    """Bytes of a blob; ``None`` for trees and gitlinks."""


@dataclass(frozen=True, slots=True)
class GrepMatch:
    path: str
    line_number: int
    line: str


@dataclass(frozen=True, slots=True)
class BlameHunk:
    """Lines from one commit that are next to each other there too."""

    start: int
    """First line in the file asked for, from 1."""
    end: int
    """Last line, included."""
    original_start: int
    """Where ``start`` is in the file as ``commit`` has it."""
    commit: str
    previous_line: int | None
    """Where in the ``previous`` version the change was made."""
    lines: tuple[str, ...]
    """Without their ``\\n``."""


@dataclass(frozen=True, slots=True)
class BlameCommit:
    author: str
    committer: str
    timestamp: int
    summary: str
    previous: str | None
    """The parent that has the file's earlier version."""
    boundary: bool
    """No parent is there to look at: a root commit, or one at the commit horizon."""
    shallow: bool
    """The commit horizon pruned a parent, so lines may be older than this commit."""


@dataclass(frozen=True, slots=True)
class Blame:
    commit: str
    """The commit asked about."""
    path: str
    total_lines: int
    """Of the whole file, also outside of the range."""
    hunks: tuple[BlameHunk, ...]
    commits: dict[str, BlameCommit]
    """The commits that the hunks name."""


@dataclass(frozen=True, slots=True)
class Node:
    name: bytes
    mode: int
    oid: str

    @property
    def is_dir(self) -> bool:
        return self.mode & 0o170000 == 0o040000

    @property
    def sort_key(self) -> bytes:
        return self.name + b"/" if self.is_dir else self.name


def text(data: bytes) -> str:
    """Git bytes as ``str``; bytes that are not UTF-8 survive as surrogates."""
    return data.decode("utf-8", "surrogateescape")


def raw(value: str) -> bytes:
    return value.encode("utf-8", "surrogateescape")


def read_tree(get: Get, oid: str) -> list[Node]:
    """The entries of a tree in Git's order."""
    kind, body = get(oid)
    if kind != "tree":
        raise RocaosCorruptionError(f"{oid} is not a tree")
    nodes = []
    for mode, name, child in tree_entries(body, len(oid) // 2):
        if name in (b"", b".", b"..") or b"/" in name:
            raise RocaosCorruptionError(f"unsafe name in {oid}")
        try:
            nodes.append(Node(name, int(mode, 8), child))
        except ValueError:
            raise RocaosCorruptionError(f"bad file mode in {oid}") from None
    nodes.sort(key=lambda n: n.sort_key)
    return nodes


def root_tree(get: Get, oid: str) -> str:
    """The tree behind a commit, tag or tree."""
    while True:
        kind, body = get(oid)
        match kind:
            case "tree":
                return oid
            case "commit":
                oid = header(body, b"tree")
            case "tag":
                oid = header(body, b"object")
            case _:
                raise RocaosInvalidArgError(f"{oid} is a file, not a tree")


# ---------------------------------------------------------------------------
# History
# ---------------------------------------------------------------------------


def _commit(oid: str, body: bytes) -> CommitEntry:
    head, _, message = body.partition(b"\n\n")
    fields: dict[bytes, str] = {}
    parents = []
    for line in head.split(b"\n"):
        key, _, value = line.partition(b" ")
        if key == b"parent":
            parents.append(text(value))
        elif key in (b"tree", b"author", b"committer"):
            fields.setdefault(key, text(value))
    if b"tree" not in fields:
        raise RocaosCorruptionError(f"commit {oid} names no tree")
    committer = fields.get(b"committer", "")
    words = committer.rsplit(" ", 2)
    try:
        timestamp = int(words[-2])
    except (IndexError, ValueError):
        timestamp = 0
    return CommitEntry(
        oid, fields[b"tree"], tuple(parents), fields.get(b"author", ""), committer, timestamp,
        text(message),
    )


def history(get: Get, start: str, shallow: bool) -> Iterator[CommitEntry]:
    """Commits from ``start``, newest committer time first as ``git log`` lists them. A missing
    parent ends a shallow history and is corruption in any other."""
    while True:
        kind, body = get(start)
        if kind != "tag":
            break
        start = header(body, b"object")
    if kind != "commit":
        raise RocaosInvalidArgError(f"{start} is a {kind}, not a commit")
    seen = {start}
    pruned: set[str] = set()
    first = _commit(start, body)
    queue = [(-first.timestamp, 0, first)]
    while queue:
        _, _, commit = heapq.heappop(queue)
        cut = False
        for parent in commit.parents:
            if parent in pruned:
                cut = True
            elif parent not in seen:
                try:
                    kind, body = get(parent)
                except RocaosNotFoundError:
                    if not shallow:
                        raise RocaosCorruptionError(f"parent {parent} is missing") from None
                    pruned.add(parent)
                    cut = True
                    continue
                if kind != "commit":
                    raise RocaosCorruptionError(f"parent {parent} is not a commit")
                seen.add(parent)
                found = _commit(parent, body)
                heapq.heappush(queue, (-found.timestamp, len(seen), found))
        if cut:
            commit = CommitEntry(
                commit.oid, commit.tree, commit.parents, commit.author, commit.committer,
                commit.timestamp, commit.message, True,
            )
        yield commit


def log_limit(max_count: int | None) -> int | None:
    if max_count is not None and max_count < 0:
        raise RocaosInvalidArgError("max_count must not be negative")
    return max_count


def path_parts(path: str) -> list[bytes]:
    return [raw(p) for p in path.split("/") if p not in ("", ".")]


def filter_log(
    get: Get,
    commits: Iterator[CommitEntry],
    tree_of: Callable[[str], str | None],
    parts: list[bytes],
    max_count: int | None,
) -> list[CommitEntry]:
    """The first ``max_count`` of ``commits`` whose entry at ``parts`` differs from that of every
    parent (a root or boundary commit: has the path). ``tree_of(parent)`` is ``None`` for a
    pruned parent."""
    trees: dict[str, dict[bytes, Node]] = {}

    def entry(tree: str) -> tuple[int, str] | None:
        found = (0o040000, tree)
        for part in parts:
            if found[0] & 0o170000 != 0o040000:
                return None
            at = found[1]
            if at not in trees:
                trees[at] = {n.name: n for n in read_tree(get, at)}
            node = trees[at].get(part)
            if node is None:
                return None
            found = (node.mode, node.oid)
        return found

    out: list[CommitEntry] = []
    if max_count == 0:
        return out
    for commit in commits:
        mine = entry(commit.tree)
        parents = [entry(t) for p in commit.parents if (t := tree_of(p)) is not None]
        if mine not in parents if parents else mine is not None:
            out.append(commit)
            if len(out) == max_count:
                break
    return out


# ---------------------------------------------------------------------------
# Blame, as ``rocaos blame`` (``rust/rocaos-cli/src/blame.rs``) attributes lines
# ---------------------------------------------------------------------------


def blame_args(path: str, start_line: int, end_line: int | None) -> str:
    """Checks the arguments of ``blame`` and returns ``path`` without redundant ``/``."""
    parts = [p for p in path.split("/") if p not in ("", ".")]
    if not parts or ".." in parts:
        raise RocaosInvalidArgError(f"invalid path {path!r}")
    if len(parts) > _MAX_DEPTH:
        raise RocaosInvalidArgError("path is nested too deeply")
    if start_line < 1 or (end_line is not None and end_line < 1):
        raise RocaosInvalidArgError("line numbers start at 1")
    return "/".join(parts)


def _anchors(mapping: list[int | None], old_lines: int) -> list[int | None]:
    """Where in the old file each line that is not kept was put in."""
    after = 0
    out: list[int | None] = []
    for kept in mapping:
        at = after if kept is None else kept
        if kept is not None:
            after = kept + 1
        out.append(min(at, old_lines - 1) + 1 if old_lines else None)
    return out


def blame(
    get: Get, start: str, path: str, shallow: bool, start_line: int, end_line: int | None
) -> Blame:
    """Attributes each line of ``path``, as ``start`` has it, to the commit that brought it in.
    Lines move to a parent for as long as it has them; there is no rename or copy detection."""
    shown = blame_args(path, start_line, end_line)
    parts = [raw(p) for p in shown.split("/")]
    seen: dict[tuple[str, int], tuple[int, str] | None] = {}
    blob = blob_of(get)

    def entry(tree: str) -> tuple[int, str] | None:
        found = (0o040000, tree)
        for depth, part in enumerate(parts):
            if found[0] & 0o170000 != 0o040000:
                return None
            key = found[1], depth
            if key not in seen:
                node = next((n for n in read_tree(get, key[0]) if n.name == part), None)
                seen[key] = None if node is None else (node.mode, node.oid)
            if (found := seen[key]) is None:
                return None
        if path.endswith("/") and found[0] & 0o170000 != 0o040000:
            return None
        return found

    def file_at(tree: str) -> str | None:
        found = entry(tree)
        return found[1] if found and found[0] & 0o170000 in (0o100000, 0o120000) else None

    while True:
        kind, body = get(start)
        if kind != "tag":
            break
        start = header(body, b"object")
    if kind != "commit":
        raise RocaosInvalidArgError(f"{start} is a {kind}, not a commit")
    head = _commit(start, body)
    if entry(head.tree) is None:
        raise RocaosNotFoundError(f"path not found: {path}")
    file = file_at(head.tree)
    if file is None:
        raise RocaosInvalidArgError(f"{path} is not a file")
    data = blob(file)
    contents = _udiff.lines(data)
    total = len(contents)

    # As in Git, bounds in the wrong order are swapped and an end past the file is cut.
    first, last = start_line, total if end_line is None else end_line
    if end_line is not None and last < first:
        first, last = last, first
    if (start_line != 1 or end_line is not None) and first > total:
        raise RocaosInvalidArgError(f"the file has only {total} lines")
    asked = range(first - 1, min(last, total))

    # line -> (commit, line in that version, previous line)
    found: dict[int, tuple[str, int, int | None]] = {}
    origins: dict[str, BlameCommit] = {}
    # The newest commit first, so that a commit has all of its lines when it is looked at.
    # ``(commit, blob, [(line, line in this version)])`` of the commits still to look at.
    pending: dict[str, tuple[CommitEntry, str, list[tuple[int, int]]]] = {}
    queue: list[tuple[int, int, str]] = []
    order = 0

    def hand_on(commit: CommitEntry, oid: str, lines: list[tuple[int, int]]) -> None:
        nonlocal order
        if not lines:
            return
        if commit.oid not in pending:
            heapq.heappush(queue, (-commit.timestamp, order, commit.oid))
            order += 1
            pending[commit.oid] = commit, oid, []
        pending[commit.oid][2].extend(lines)

    hand_on(head, file, [(i, i) for i in asked])
    while queue:
        _, _, oid = heapq.heappop(queue)
        if oid not in pending:
            continue
        commit, mine, lines = pending.pop(oid)
        cut = False
        present = 0
        parents: list[tuple[CommitEntry, str]] = []  # those that have the file
        for parent in commit.parents:
            try:
                kind, body = get(parent)
            except RocaosNotFoundError:
                if not shallow:
                    raise RocaosCorruptionError(f"parent {parent} is missing") from None
                cut = True
                continue
            if kind != "commit":
                raise RocaosCorruptionError(f"parent {parent} is not a commit")
            present += 1
            older = _commit(parent, body)
            if theirs := file_at(older.tree):
                parents.append((older, theirs))
        # A parent with the very same file takes everything.
        if same := next((p for p in parents if p[1] == mine), None):
            hand_on(*same, lines)
            continue
        current = _udiff.lines(blob(mine)) if parents else []
        previous = None
        anchors: list[int | None] = []
        for older, theirs in parents:
            if not lines:
                break
            old = _udiff.lines(blob(theirs))
            mapping = _udiff.line_map(old, current)
            if previous is None:
                previous = older.oid
                anchors = _anchors(mapping, len(old))
            passed = [(line, mapping[here]) for line, here in lines if mapping[here] is not None]
            lines = [(line, here) for line, here in lines if mapping[here] is None]
            hand_on(older, theirs, passed)
        if not lines:
            continue
        for line, here in lines:
            found[line] = oid, here + 1, anchors[here] if anchors else None
        if oid not in origins:
            message = commit.message.split("\n")
            summary = next((s.removesuffix("\r") for s in message if s.strip()), f"({oid})")
            origins[oid] = BlameCommit(
                commit.author, commit.committer, commit.timestamp, summary, previous,
                not present or cut, cut,
            )
    if len(found) != len(asked):
        raise RocaosCorruptionError("cyclic commit history")

    hunks: list[BlameHunk] = []
    run: list[int] = []
    for line in asked:
        run.append(line)
        oid, original, previous_line = found[run[0]]
        if line + 1 in found and found[line + 1][:2] == (oid, original + len(run)):
            continue
        hunks.append(
            BlameHunk(
                run[0] + 1, line + 1, original, oid, previous_line,
                tuple(text(contents[i].removesuffix(b"\n")) for i in run),
            )
        )
        run = []
    # In the order of their first line.
    commits = {h.commit: origins[h.commit] for h in hunks}
    return Blame(head.oid, shown, total, tuple(hunks), commits)


# ---------------------------------------------------------------------------
# Trees
# ---------------------------------------------------------------------------


def ls_tree(get: Get, tree: str, path: str, recursive: bool) -> list[TreeEntry]:
    """The entries of ``tree``, or of its ``path``: the content of a directory, or the one entry
    that is none. With ``recursive``, the files below instead of directories."""

    def listed(name: bytes, node: Node) -> TreeEntry:
        kind = "tree" if node.is_dir else "commit" if node.mode & 0o170000 == 0o160000 else "blob"
        size = None
        if kind == "blob":
            found, body = get(node.oid)
            if found != "blob":
                raise RocaosCorruptionError(f"{node.oid} is not a blob")
            size = len(body)
        return TreeEntry(text(name), f"{node.mode:06o}", kind, node.oid, size)

    missing = RocaosNotFoundError(f"path not found: {path}")
    parts = [raw(p) for p in path.split("/") if p]
    prefix = b""
    for index, part in enumerate(parts):
        node = next((n for n in read_tree(get, tree) if n.name == part), None)
        if node is None:
            raise missing
        if node.is_dir:
            prefix += part + b"/"
            tree = node.oid
        elif index == len(parts) - 1 and not path.endswith("/"):
            return [listed(prefix + part, node)]
        else:
            raise missing

    out: list[TreeEntry] = []
    stack = [(prefix, iter(read_tree(get, tree)))]
    while stack:
        base, rest = stack[-1]
        node = next(rest, None)
        if node is None:
            stack.pop()
        elif recursive and node.is_dir:
            if len(stack) > _MAX_DEPTH:
                raise RocaosInvalidArgError("tree is nested too deeply")
            stack.append((base + node.name + b"/", iter(read_tree(get, node.oid))))
        else:
            out.append(listed(base + node.name, node))
    return out


# ---------------------------------------------------------------------------
# Diff
# ---------------------------------------------------------------------------


def _under(path: bytes, prefix: bytes) -> bool:
    return not prefix or path == prefix or path.startswith(prefix + b"/")


def changes(
    get: Get, old: str | None, new: str | None, path_prefix: str
) -> Iterator[tuple[bytes, _udiff.Side, _udiff.Side]]:
    """``(path, old, new)`` of each changed file, symlink or gitlink in Git's order. Subtrees
    with equal ids are not read."""
    if old and new and len(old) != len(new):
        raise RocaosInvalidArgError("the two sides are in different hash namespaces")
    wanted = raw(path_prefix.rstrip("/"))

    def walk(old: str | None, new: str | None, prefix: bytes, depth: int):
        if old == new:
            return
        if depth > _MAX_DEPTH:
            raise RocaosInvalidArgError("tree is nested too deeply")
        sides = [{n.sort_key: n for n in read_tree(get, t)} if t else {} for t in (old, new)]
        for key in sorted(sides[0].keys() | sides[1].keys()):
            a, b = (side.get(key) for side in sides)
            node = a or b
            path = prefix + node.name
            if not (_under(path, wanted) or (node.is_dir and _under(wanted, path))):
                continue
            if node.is_dir:
                yield from walk(a and a.oid, b and b.oid, path + b"/", depth + 1)
            else:
                sides_of = [(n.mode, n.oid) if n else None for n in (a, b)]
                if sides_of[0] != sides_of[1]:
                    yield path, sides_of[0], sides_of[1]

    return walk(old, new, b"", 0)


def blob_of(get: Get) -> Callable[[str], bytes]:
    def blob(oid: str) -> bytes:
        kind, body = get(oid)
        if kind != "blob":
            raise RocaosCorruptionError(f"{oid} is not a blob")
        return body

    return blob


def check_context(context_lines: int) -> int:
    if context_lines < 0:
        raise RocaosInvalidArgError("context_lines must not be negative")
    return context_lines


def diff(get: Get, old: str | None, new: str | None, context: int, path_prefix: str) -> str:
    blob = blob_of(get)
    return text(
        b"".join(
            _udiff.patch(path, a, b, blob, context)
            for path, a, b in changes(get, old, new, path_prefix)
        )
    )


# ---------------------------------------------------------------------------
# Search
# ---------------------------------------------------------------------------


def matcher(pattern: str, fixed: bool, ignore_case: bool) -> re.Pattern[bytes]:
    if not pattern:
        raise RocaosInvalidArgError("pattern must not be empty")
    data = raw(pattern)
    try:
        return re.compile(re.escape(data) if fixed else data, re.IGNORECASE if ignore_case else 0)
    except re.error as error:
        raise RocaosInvalidArgError(f"bad pattern: {error}") from None


def grep_prefix(path_prefix: str) -> str:
    """``./a/b/`` as ``a/b``."""
    prefix = path_prefix.removeprefix("./").strip("/")
    return "" if prefix == "." else prefix


def scan(pattern: re.Pattern[bytes], data: bytes, max_count: int | None) -> list[tuple[int, str]]:
    """``(line number, line)`` of the matching lines; none for a binary content."""
    if 0 in data[:_BINARY_PROBE]:
        return []
    lines = data.split(b"\n")
    if not lines[-1]:
        lines.pop()
    hits: list[tuple[int, str]] = []
    for number, line in enumerate(lines, 1):
        if max_count is not None and len(hits) >= max_count:
            break
        if pattern.search(line):
            hits.append((number, text(line)))
    return hits


def grep(
    get: Get,
    tree: str,
    pattern: re.Pattern[bytes],
    path_prefix: str,
    max_count: int | None,
) -> list[GrepMatch]:
    """Matches in the regular files below ``tree`` in path order. Each distinct blob is read and
    scanned once, each distinct tree read once."""
    prefix = raw(grep_prefix(path_prefix))
    trees: dict[str, list[Node]] = {}
    blobs: dict[str, list[tuple[int, str]]] = {}
    barren: set[str] = set()  # trees searched as a whole without a match
    out: list[GrepMatch] = []

    def walk(oid: str, base: bytes, depth: int) -> None:
        if depth > _MAX_DEPTH:
            raise RocaosInvalidArgError("tree is nested too deeply")
        if oid not in trees:
            trees[oid] = read_tree(get, oid)
        before = len(out)
        for node in trees[oid]:
            path = base + node.name
            inside = _under(path, prefix)
            if node.is_dir:
                above = prefix.startswith(path + b"/")
                if (inside or above) and not (inside and node.oid in barren):
                    walk(node.oid, path + b"/", depth + 1)
                continue
            if not inside or node.mode & 0o170000 != 0o100000:
                continue
            if node.oid not in blobs:
                blobs[node.oid] = scan(pattern, blob_of(get)(node.oid), max_count)
            name = text(path)
            out.extend(GrepMatch(name, number, line) for number, line in blobs[node.oid])
        if len(out) == before and _under(base[:-1], prefix):
            barren.add(oid)

    walk(tree, b"", 0)
    return out
