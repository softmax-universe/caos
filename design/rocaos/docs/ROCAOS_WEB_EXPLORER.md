# The web explorer of `rocaos serve`

`rocaos serve <store> --http <addr:port>` serves a web page next to Git and the APIs, on the same
address. Open `http://<addr:port>/` in a browser. There is nothing to install or turn on. The
pages are rendered by the server, run no script and load nothing from anywhere else.

## Pages

| Route | Shows |
|---|---|
| `/`, `/ui` | `git clone` and `rocaos sync` commands, branches, tags, workspaces, store size and `.tar.gz` downloads |
| `/ui/tree?ref=<ref>&path=<dir>` | a directory: mode, kind, object id, size, and its `README.md` or `README` |
| `/ui/blob?ref=<ref>&path=<file>` | a file with line numbers (`#L7` links to a line) |
| `/ui/blob?...&raw=1` | the file itself |
| `/ui/log?ref=<ref>&limit=<n>` | commits, newest first (50 by default, at most 1000) |
| `/ui/diff?commit=<ref_or_oid>` | what a commit changed against its first parent |
| `/ui/diff?base=<ref>&head=<ref>` | the changes between two refs or commits, optionally below `&path=` |

`tree` and `blob` take `workspace=<ws>` instead of `ref`, and `diff` takes `base_workspace=` and
`head_workspace=`. A `<ref>` is what [`/log`, `/tree` and `/diff`](GIT_LOG_TREE_AND_DIFF.md)
accept: a full object id, `HEAD`, a ref, a tag or a branch; `HEAD` if left out. A diff is the
same structural diff as `rocaos diff`: equal subtrees are not read.

- `160000` gitlinks are marked and not followed. Symlinks show their target.
- A file with a NUL byte is binary: it is offered for download and not shown. `raw=1` sends
  UTF-8 text as `text/plain; charset=utf-8` and anything else as an
  `application/octet-stream` attachment.
- With a [commit horizon](HORIZON_COMMIT_GC.md), a commit whose parent was pruned is marked
  *shallow boundary*. Its commit page shows every file as added.
- A SHA-256 ref is linked by its object id, since a name in both namespaces means the SHA-1 ref.

Limits of one page: files over 2 MiB or 50,000 lines are only offered raw; a diff shows patches
for its first 300 files and at most 256 KiB of each; the dashboard lists 500 branches, tags and
workspaces each.

## Who may read

Without `--bearer-token-file` anyone who reaches the address can browse, including the workspace
names and the store's size. The `/metrics` and `/admin/*` endpoints stay off, as before.

With `--bearer-token-file` the pages need either `Authorization: Bearer <token>` (or Basic auth
with the token as password) or a session cookie. A browser without one gets a login form; the
form posts the token to `/ui/login`, which sets a `HttpOnly; SameSite=Strict` cookie.

- The cookie holds a random value made at start, never the token. It ends when the browser
  session does or the server restarts. There is no logout button.
- The cookie only authorizes `GET` and `HEAD` of the pages and of `/archive` (for the download
  links). Git, `/object`, `/ref`, `/sync`, `/replicate`, `/log`, `/tree`, `/diff`, `/metrics` and
  `/admin/*` need the `Authorization` header as before.
- `rocaos serve` speaks plain HTTP, so the cookie has no `Secure` flag. Put TLS in front of it
  on any network you do not trust, as for the token itself.

## Untrusted repository contents

Ref names, workspace ids, paths, authors, messages and file contents are HTML-escaped, and links
percent-encode them. Every page is sent with

```
Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; form-action 'self'
X-Content-Type-Options: nosniff
X-Frame-Options: DENY
Referrer-Policy: no-referrer
```

`raw=1` responses carry the same headers, so a browser does not run a repository's file as a page.

## What is read

Files, trees and commits are read from the published snapshot without the writer lock. The
dashboard's workspace list and store size, and opening a workspace, take that lock briefly. As
with `GET /tree`, opening a workspace that mounts an older snapshot makes the engine store its
tree objects. No page creates or moves a ref.
