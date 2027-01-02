# Streaming tar / tar.gz archives

`rocaos archive` and `GET /archive` on `rocaos serve` turn a commit, tree, tag, branch or live
`LtHash1024` workspace into a source tarball. Files are read from a lock-free snapshot of the store
and go straight to the output: there is no checkout, no `git clone` and no temporary copy of a file.

## CLI

```sh
rocaos archive <store> <ref_or_oid> <out.tar|out.tar.gz|-> [--format tar|tar.gz] [--prefix <dir/>]
rocaos archive <store> --workspace <ws> <out.tar|out.tar.gz|-> [--format tar|tar.gz] [--prefix <dir/>]
```

* `<ref_or_oid>` is a 40- or 64-hex object id, `HEAD`, a full ref name, or a short tag or branch
  name (a tag wins over a branch of the same name, as in Git). SHA-1 refs are tried before SHA-256
  ones; `--sha1` / `--sha256` choose one namespace. A commit or tag is followed to its tree.
* Without `--format`, an output name ending in `.tar.gz` or `.tgz` gives `tar.gz`, anything else
  (including `-`, standard output) gives `tar`.
* `--prefix` puts everything under a relative directory; a missing final `/` is added.
* An output file is written as `<out>.partial-<pid>` and renamed when it is complete, so a failure
  leaves neither half an archive nor a damaged older file.
* The store lock is released once the snapshot is taken. Like other CLI commands, `archive` cannot
  open a store while `rocaos serve` runs on it: use the endpoint then.

## HTTP

```sh
curl --fail -H "Authorization: Bearer $(cat token)" \
  "http://host:port/archive?ref=main&format=tar.gz&prefix=project/" -o project.tar.gz
```

| Parameter   | Meaning                                                |
|-------------|--------------------------------------------------------|
| `ref`       | As `<ref_or_oid>` above. Exactly one of `ref` and      |
| `workspace` | `workspace` is required.                               |
| `format`    | `tar` (default) or `tar.gz`                            |
| `prefix`    | As `--prefix`                                          |

With `--bearer-token-file` the request needs the token, like every route but `/healthz`. The
response is chunked (`application/x-tar` or `application/gzip`). Unknown names give `404`, bad
parameters `400`. The writer lock is held only to resolve the source, not while the body is sent.

A failure found after the response has started (for example a damaged record) closes the connection
without the final chunk, which `curl` reports as an error: **check the exit status before using the
file**. An HTTP/1.0 client has no chunks; it sees a truncated archive (no end blocks, or no gzip
trailer) instead.

## Format

* POSIX `ustar`. A path or link target longer than 100 bytes is carried in a PAX extended header.
* The bytes depend only on the tree, the prefix and the format: every name of one tree gives the
  same archive. Entries are in bytewise path order (directories compared with their final `/`),
  and uid, gid and mtime are `0`, without owner names. The commit id and time are not included.
* Modes: directories `0755`, files `0755` if executable and `0644` otherwise, symlinks (`120000`)
  as symlink entries. Gitlinks (`160000`) are left out, with no directory in their place.
* `tar.gz` is a single RFC 1952 member without name or time, compressed by the built-in encoder
  (fixed Huffman codes, stored blocks for incompressible data). It is larger than `gzip -6` output.
* Trees with names that could leave the extraction directory (`..`, `/`, `.git`, or one name used
  twice) are refused.

Differences from `git archive`: `.gitattributes` (`export-ignore`, `export-subst`, line-ending
conversion) is not applied, and the header fields above differ. Names, order, types, executable
bits, link targets and file contents are the same.

## Memory and writes

One tree per directory level, one file object and, for gzip, a 64 KiB window are held at a time.
Opening the snapshot copies the object index, as for every reader (`rocaos serve` reuses the one it
has published). A ref or object archive writes nothing. A workspace archive first stores the
workspace's **tree objects** in the store (as `rocaos workspace checkpoint` does, without a ref);
they are unreferenced and reclaimed by GC.

Tests: `rust/rocaos-cli/tests/streaming_tar_archive.rs`.
