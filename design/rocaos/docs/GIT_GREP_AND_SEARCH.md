# Code search: `rocaos grep`, `GET /grep` and `/ui/search`

Search the files of a commit, tree, ref or live workspace straight from the store. Nothing is
checked out, and each distinct blob is decompressed and scanned once, however many paths, COW
mounts or copied subtrees name it.

## Command line

```
rocaos grep <store> <pattern> [<ref_or_oid>|--workspace <ws>] [-i|--ignore-case]
    [-F|--fixed-strings] [-n|--line-number] [-C|--context <lines>] [-a|--text]
    [--max-count <n>] [<path_prefix>] [--json]
```

- The target is `HEAD` if left out: the recorded head, else `refs/heads/main`. A `<path_prefix>`
  (a file or directory) comes after the target, so name the target to give one:
  `rocaos grep store TODO HEAD src`. With `--workspace`, it is the only further argument.
- Put a pattern that starts with `-` after `--`. Flags must then come before the `--`:
  `rocaos grep -n store -- -dash- HEAD`.
- Output is `<path>:<text>`, or `<path>:<line>:<text>` with `-n`, in bytewise path order. With
  `-C`, context lines use `-` in place of `:`, and `--` separates groups, as in `git grep`.
  A path with control characters, `"` or `\` is quoted.
- `--max-count` limits the matching lines of each file.
- A blob with a NUL byte in its first 8 KiB is binary and passed over, unless `-a`/`--text`.
  Symlinks (`120000`) and gitlinks (`160000`) are not searched.
- Exit code 0 with a match, 1 with none, otherwise as for other commands (2 for a bad pattern).

`--json` prints

```json
{"matches":[{"path":"src/a.rs","line":3,"oid":"…","text":"fn a() {}"}],
 "truncated":false,"blobs_scanned":12}
```

With `-C`, each match also has `before` and `after`, arrays of `{"line","text"}`. Paths and text
that are not UTF-8 have the other bytes replaced by U+FFFD.

Like `log` and `diff`, the command takes the store's lock only to resolve the target and take a
snapshot reader; the search itself does not hold it. It cannot open a store that
`rocaos serve` is running on: use `GET /grep` there.

## Patterns

The engine is written on `std` alone and runs as a Thompson NFA, so a search takes time in
proportion to pattern size times text size, for every pattern. There is no backtracking.

| Syntax | Meaning |
|---|---|
| `abc`, `\.`, `\x41`, `\n \t \r \f \v` | literal bytes |
| `.` | any byte |
| `^`, `$`, `\b`, `\B` | start and end of a line, word boundary and its negation |
| `\d \w \s`, `\D \W \S` | ASCII digit, word character, space, and their negations |
| `[a-z_]`, `[^0-9]`, `[[:alpha:]]` | character classes |
| `a\|b`, `(…)`, `(?:…)` | alternation and grouping (no captures) |
| `* + ? {m} {m,} {,n} {m,n}` | repetition; counts up to 1000 |

A `{` that does not start a count is literal. Lazy forms (`*?`) are accepted and select the same
lines. Back-references and look-around are refused. A pattern is at most 4096 bytes and 5000
instructions once repetitions are expanded.

Matching is by bytes, like `git grep` in the C locale: `.` and `[^…]` match one byte of a
multi-byte character, and `-i` folds ASCII letters only. `[^…]` takes no non-ASCII character.
`-F` takes the pattern as a literal string.

One known difference from `git grep`: for a file that ends in a newline, `git grep` also reports
`^$` behind that newline. `rocaos grep` reports only lines the file has.

## `GET /grep`

```
GET /grep?q=<pattern>&ref=<ref>&workspace=<ws>&path=<prefix>&i=<0|1>&fixed=<0|1>&limit=<n>
```

Only `q` is required; give at most one of `ref` (default `HEAD`) and `workspace`. The answer is
the JSON above, without context. Binary files are passed over.

It is bounded: `limit` is 200 matching lines by default and at most 2000 (larger values are cut
to that); a line longer than 1000 bytes is cut around its first match and marked
`"text_truncated":true`; and a request searches for at most 10 seconds. `"truncated":true` says
that there may be more matches than answered.

Errors: 400 for a bad pattern or parameter, 404 for an unknown ref or workspace.

With `--bearer-token-file`, the request needs the `Authorization` header or the web explorer's
session cookie. The cookie reads only: it works for `GET` and `HEAD`.

## `/ui/search`

Every page of the [web explorer](ROCAOS_WEB_EXPLORER.md) has a search box in its header, which
searches `HEAD`. Directory and file pages link to a search of their ref or workspace. The page
itself takes the parameters of `GET /grep`, shows matches in `<mark>` and links each line to
`/ui/blob?...#L<line>`. It uses no script; all paths and lines are HTML-escaped, and it is sent
with

```
Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'
X-Content-Type-Options: nosniff
X-Frame-Options: DENY
```

Files too large for `/ui/blob` to show (2 MiB or 50,000 lines) are searched, but their line
links open a page that only offers the raw file.
