# Blame and file history without a checkout

`rocaos blame` says which commit brought in each line of a file, and `rocaos log -- <path>` lists
the commits that changed a file or directory. Both read a store directly, from a lock-free
snapshot; no working tree is made. `rocaos serve` answers the same over HTTP.

```sh
rocaos log <store> [<ref_or_oid>] [-n <limit>] [--json] -- <path>
rocaos blame <store> <path> [<ref_or_oid>] [-L <start>,<end>] [--porcelain|--json]
```

A `<ref_or_oid>` is as for [`rocaos log`](GIT_LOG_TREE_AND_DIFF.md) and defaults to `HEAD`.
Paths are whole, from the root.

## What is read

Only the trees along `<path>` are read: for `a/b/c` the root tree, `a` and `a/b`, never a tree
or file beside them. A tree shared by several commits is read once. A commit that has the same
object id at `<path>` as its parent is passed over without reading any file content.

## `log -- <path>`

Lists the commits `git log -- <path>` lists, in its order: a commit is left out if a parent has
the path as it has it, and only that parent is followed from a merge. A path that was never
there gives an empty list. `-n` counts listed commits. `--json` and the text form are those of
`log`.

## `blame`

Each line moves from a commit to a parent for as long as the parent has it, over all parents of
a merge. The commit where it stops is the one it is attributed to. `-L` takes `<start>,<end>`,
`<start>,`, `,<end>` or `<start>,+<count>`.

The default output is one line per line of the file: commit, author, author date and line
number. `^` before the id marks a root commit and `~` the commit horizon.

`--porcelain` is the format of `git blame --porcelain`, with one more header, `shallow`, on a
commit at the horizon. `--json` prints

```json
{"commit": "<asked for>", "path": "a", "total_lines": 2,
 "hunks": [{"start": 1, "end": 2, "original_start": 1, "commit": "<oid>",
            "previous_line": 1, "lines": ["first", "second"]}],
 "commits": {"<oid>": {"author": "...", "committer": "...", "timestamp": 0, "summary": "...",
                       "previous": "<parent oid or null>", "boundary": false,
                       "shallow": false}}}
```

`previous` is the parent that has the file's earlier version, and `previous_line` the line of
that version where the hunk's change was made (both `null` where there is none). JSON replaces
bytes that are not UTF-8.

### The commit horizon

In a store with a [commit horizon](HORIZON_COMMIT_GC.md), blame stops where parents were
pruned. Lines that reach that floor are attributed to it and marked (`shallow`, `~`): they may
be older. In a store that never had a horizon a missing parent is corruption (exit code 3).

### Differences from `git blame`

- No rename, move or copy detection: history is that of `<path>`. A renamed file is attributed
  to the commit that renamed it.
- No indent heuristic (as `git blame --no-indent-heuristic`), so where a change could sit in
  more than one place the two may choose differently. In large files with many repeated lines
  Git's diff also takes shortcuts that `rocaos` does not.
- A line range is one `-L`, by numbers only. Only committed files can be blamed, not a live
  workspace.

## HTTP

| Endpoint | Parameters | Answer |
| --- | --- | --- |
| `GET /blame` | `path` (required), `ref` (`HEAD`), `start`, `end` | the JSON above |
| `GET /ui/blame` | `path`, `ref` (`HEAD`), `start`, `end` | a page |

With `--bearer-token-file` both take the `Authorization` header or the explorer's read-only
session cookie. `HEAD` works too.

The page, linked from a file's `/ui/blob` page, shows the lines with their hunks. Each hunk
links to its commit's diff (`/ui/diff?oid=<commit>`, the same page as `?commit=`) and, where
there is one, to the version before it (`/ui/blob?ref=<parent>&path=<path>#L<line>`). It runs no
script, is sent with `default-src 'none'` and escapes everything from the repository. As on
`/ui/blob`, binary files and files over 2 MiB or 50,000 lines are not shown.
