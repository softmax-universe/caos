# `/object` slab encoding (Milestone 2)

`postGitObject160` / `postGitObject256`, including the unchanged C entrypoints
`rocaos_post_object_sha1` / `rocaos_post_object_sha256`, now select representations without
handles or caller-supplied lineage. Git ids are computed over the canonical uncompressed
`<kind> <length>\0<body>` bytes; GET still returns those exact bytes.

## Selection and bounds

* Six independent recent-candidate sets: blob/tree/commit × SHA-1/SHA-256. Each is divided
  into 32 log2-size buckets with eight entries per bucket. Candidates contain only an oid,
  length, and eight bottom-k hashes of rolling 16-byte windows, not retained payload copies.
* Search the current bucket and its two neighbours on either side (within a 4× size ratio).
  Rank by sketch overlap, prefer recent ties, and try at most two live bases. No all-store
  scan. Candidate buffers are disposable and start empty after reopen; compression still
  works immediately, while cross-version delta selection warms up on subsequent POSTs.
* For objects 64 B–32 MiB, compare full raw/zlib against Git COPY/INSERT raw/zlib deltas.
  Store zlib only when smaller than its raw counterpart; store a delta only when smaller
  than the best full-object representation. Smaller/larger objects still get zlib.
* A physical chain can have at most 16 delta edges. Logical handle-blob chain depth is also
  considered before using a base. At the limit, select a shallower candidate or a full
  anchor. Same-kind, same-hash-namespace bases only. Reposting a retained base writes a
  full anchor, preventing cycles when historical ids recur.
* `src/rocaos_deflate.nim` implements LZ77 (32-KiB window, 258-B max match, bounded hash
  chains), fixed/dynamic canonical Huffman codes, and Adler-32 in Nim. No zlib shared
  library, new Nim package, or extra C linker flag is required. The bounded inflater
  accepts stored/fixed/dynamic Deflate blocks and refuses excess output, truncation,
  invalid operands, checksum failures, and trailing bytes.

## Disk compatibility

The 77-byte `RPK1` header and 16-byte SHA-256 record tag do not change. Plain kinds 0–6
remain readable exactly as before (kind 1 is the existing handle REF_DELTA format).
For ordinary `/object` kinds 0, 2, 3, 4, 5, 6, two versioned tag bits select the new forms:

| Kind bit | Meaning |
| --- | --- |
| `0x20` | Git delta bytecode against the header's 32-byte base key |
| `0x40` | Payload is one RFC 1950 zlib stream (inflate before patching a delta) |

Header `uncompressedLen` always means the reconstructed object body length; `payloadLen`
means the actual stored byte count. The tag covers the entire header (including both
lengths and both keys) and the stored payload. `baseOid` is zero for full records.

A framed POST's WAL flag `0x02` adds kind, physical record length, chain depth and base key
before the existing graph edges. These survive historical byte-0 replay after segments
have been evacuated or unlinked. `RIS1` version 3 adds a physical record table after the
existing sections, preserving representation tags, base keys and exact stored lengths.
Version 1/2 snapshots and all old raw records are still accepted. **Never downgrade a store
written by this version:** older readers do not understand the new tags and may truncate it.

## Liveness and crash safety

Delta bases are a property of the *records*, not of the Git graph, so GC semantics (which ids
answer LIVE / TOMBSTONED / MISSING) are unchanged. When Stage-2 reclaims a base that a
surviving record still needs, the id is reclaimed as before but its record stays: it is counted
in its segment (which is therefore not unlinked), listed in snapshots, and evacuated verbatim.
The record is dropped by a later Stage-2 once nothing deltas against it. So a delta object that
is retained, touched or revived always reconstructs. The cost is that reclaimed bases occupy
disk while dependents live (at most 16 per chain).

The data fsync -> WAL fsync order and evacuation order are unchanged, as is incomplete
EOF-tear truncation. Framed records are handled like raw ones. A mid-file bit flip refuses a
cold (byte-0) open with `ROCAOS_ERR_CORRUPTION` and no disk mutation. With a valid `index.snap`,
slab bytes older than the snapshot are not read at open (startup stays O(tail)): the damaged
record fails its tag check when read, and `rocaos_get_object_*` returns
`ROCAOS_ERR_CORRUPTION` for that live id, and for any delta that depends on it.

## Verification and measurement scope

`REQUIRE_NIM=1 bash scripts/check_rocaos.sh` includes:

* independent Python-zlib fixtures, randomized round trips, stored/fixed/dynamic blocks,
  bounds, checksum failures and truncated/trailing zlib input;
* multi-step edited blobs and 24-entry Git trees in **both** namespaces, real Git hash
  verification and compressed loose-file baselines, checking allocated `st_blocks * 512`
  bytes (including WAL, snapshot, directories and slabs, not merely payload sizes);
* chains reaching depth 16, full anchors, snapshot/cold reopen, rollover, Stage-1 revival,
  Stage-2 protection/unlink, sparse evacuation, incomplete compressed-record/WAL EOF tears,
  cold-open refusal of framed corruption with zero disk mutation, and read-time refusal after
  a snapshot reopen;
* equivalent multi-step replay via the C ABI, linked against static and shared libraries,
  byte-identical canonical-object reads and Git SHA-1/SHA-256 agreement.

These are synthetic Layer-1 regression workloads, not production replay results or the
four-way replay benchmark (item #4a). Canonical filesystem tests require an actual ext4 `/tmp` and
`/usr/bin/git`; overlayfs runs can exercise functional behaviour but cannot establish ext4
performance or publish ext4 measurements. Existing `results/` measurements remain historical.
