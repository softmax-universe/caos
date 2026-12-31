"""``.gitignore`` patterns (see ``gitignore(5)``). Paths are ``/``-separated strings."""

from __future__ import annotations

import re


def _translate(pattern: str) -> str:
    out = []
    i, n = 0, len(pattern)
    while i < n:
        c = pattern[i]
        at_start = i == 0 or pattern[i - 1] == "/"
        if c == "*" and pattern.startswith("**", i) and at_start and pattern[i + 2 : i + 3] in ("", "/"):
            if i + 2 == n:
                out.append(".*")
                i += 2
            else:
                out.append("(?:[^/]*/)*")
                i += 3
            continue
        if c == "*":
            out.append("[^/]*")
        elif c == "?":
            out.append("[^/]")
        elif c == "\\" and i + 1 < n:
            i += 1
            out.append(re.escape(pattern[i]))
        elif c == "[":
            start = i + 1
            negated = pattern[start : start + 1] in ("!", "^")
            start += negated
            end = pattern.find("]", start + 1)
            if end < 0:
                out.append(re.escape(c))
            else:
                body = pattern[start:end].replace("\\", "").replace("[", "\\[")
                out.append(f"(?!/)[{'^' if negated else ''}{body}]")
                i = end
        else:
            out.append(re.escape(c))
        i += 1
    return "".join(out)


class Rules:
    """The patterns of one ``.gitignore``; ``base`` is its directory, ``""`` or ending in ``/``."""

    def __init__(self, base: str, text: bytes) -> None:
        self.base = base
        self.patterns: list[tuple[re.Pattern[str], bool, bool]] = []
        for line in text.decode("utf-8", "surrogateescape").splitlines():
            stripped = line.rstrip(" ")
            if stripped.endswith("\\") and stripped != line:
                stripped += " "
            if not stripped or stripped.startswith("#"):
                continue
            negated = stripped.startswith("!")
            if negated:
                stripped = stripped[1:]
            directory_only = stripped.endswith("/")
            stripped = stripped.rstrip("/")
            anchored = "/" in stripped
            stripped = stripped.removeprefix("/")
            if not stripped:
                continue
            regex = ("" if anchored else "(?:.*/)?") + _translate(stripped)
            try:
                compiled = re.compile(regex, re.DOTALL)
            except re.error:
                continue  # like Git, a malformed pattern matches nothing
            self.patterns.append((compiled, negated, directory_only))


def ignored(stack: list[Rules], path: str, is_dir: bool) -> bool:
    """The last matching pattern wins; deeper files (later in ``stack``) take precedence."""
    for rules in reversed(stack):
        relative = path[len(rules.base) :]
        for regex, negated, directory_only in reversed(rules.patterns):
            if (is_dir or not directory_only) and regex.fullmatch(relative):
                return not negated
    return False
