# Online scrub and hot backup

## Scrub

| Entry point | Needs | Runs next to a writer |
| --- | --- | --- |
| `rocaos_reader_scrub`, `Reader::scrub`, `Store::scrub_online` | a snapshot reader | yes, no lock while reading |
| `rocaos_scrub_dir`, `rocaos::scrub_dir`, `rocaos scrub <store> [--json]` | the directory only | yes, any process; also on a store that refuses to open |

Both `pread` what was committed when the scrub started and never write. The first uses the
reader's descriptors (slabs and `cells.slab`, opened with the reader) and watermarks; a `.ridx` is
opened by name while its segment is checked, and read from the reader's mapping if it has been
unlinked, so a concurrent compaction takes nothing from it. The second takes the watermarks from the intact WAL frames
and `index.snap`; it does not call `open`, which would recover (truncate, rebuild `.ridx`).
`Store::scrub_online` holds the store lock only to open the reader (one `fsync` of pending bytes).

What is checked:

- every `RPK1` record of every segment: header, tag, payload, and the object hash, resolving
  delta chains between slab records (a delta on a cell-backed or collected base is checked by
  its tag only);
- every sealed `.ridx`: header, SHA-256 trailer, and each entry against its record;
- every non-zero 64-byte cell, multi-cell commits as a whole, and the first cell of each span
  against the name the index gives it;
- every all-zero cell that the index points at (in directory mode, the `index.snap` spans and
  the cells named by WAL frames after it): it is reported as `cell_invalid`. Other zero cells are
  padding, or blocks that compaction turned into holes;
- in directory mode also WAL frames followed by valid ones, and the `index.snap` checksum.

A finding is `(seg_id, offset, oid_hex, failure_kind)`; at most 4096 are collected.

| `failure_kind` | `seg_id` | `offset` |
| --- | --- | --- |
| `record_header`, `record_checksum`, `record_payload`, `object_hash_mismatch` | segment | start of the `RPK1` record |
| `ridx_entry_mismatch` | segment | start of the record the entry describes |
| `ridx_header`, `ridx_checksum` | segment | byte in the `.ridx` |
| `slab_truncated`, `slab_missing` | segment | file length, or 0 |
| `cell_invalid`, `cell_group`, `cell_digest_mismatch`, `cells_truncated` | 0 | byte in `cells.slab` |
| `wal_frame` | WAL number | byte in that file |
| `snapshot_checksum` | 0 | start of the `index.snap` trailer |

A damaged record is reported once; deltas that depend on it are not listed again.

The CLI exits 0 when intact and 3 on findings. `--json` prints
`{"ok":..,"segments":..,"ridx":..,"records":..,"cells":..,"findings":[..]}`.

Limits:

- Some cells cannot prove themselves: seal and conflict markers, and external-reference heads.
  Their alphabet and structure are checked, and a span's name where the index has it (in
  directory mode, spans up to the last `index.snap`). A flip that leaves them well formed in
  those cases is not found.
- A zeroed seal or conflict marker is only found by `scrub_dir`, while a WAL frame after the
  last `index.snap` names it.
- A missing `.ridx` is not damage: open rebuilds it.
- The tail of the newest WAL file is not judged: a writer may be in the middle of it. Older
  WAL files are complete, so their tails are.
- Memory is linear in the number of records.

## Hot backup

`rocaos_hot_backup` / `Store::hot_backup(dst)` / `rocaos backup <src_store> <dst_dir>`:

1. writes `index.snap` (which syncs, prunes the WAL and may compact `cells.slab`);
2. hard-links sealed `.slab` and `.ridx` files, or copies them across filesystems;
3. copies the active segment, WAL and `cells.slab` up to the snapshot watermarks (keeping holes),
   `index.snap` and `*.conf`;
4. `fsync`s and renames `<dst_dir>.partial-<pid>` to `<dst_dir>`.

`dst_dir` must be absent or empty and outside the store. A crash leaves at most the `.partial-*`
directory, which can be deleted.

It is a writer call: snapshot readers go on, and the next write waits until the clone is done.
The wait grows with `index.snap`, `cells.slab` and the active segment (and with all sealed
segments if they have to be copied).

The CLI opens the source as its writer, so it exits 7 while another process (such as
`rocaos serve`) holds the store; that process has to call `Store::hot_backup` itself. After the
backup the CLI scrubs the clone and walks its refs as `fsck` does.

**Hard links share the bytes.** The clone survives GC, compaction and removal of the source, but
not damage to a shared sealed file. For protection against media faults back up to another
filesystem, and scrub both.
