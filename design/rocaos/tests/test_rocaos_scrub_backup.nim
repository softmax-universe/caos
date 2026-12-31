## Online scrub (targeted bit flips in `.slab`, `.ridx`, deltas and cells, next to a writer) and
## point-in-time hot backup across rollover and horizon GC.
## Build with `--threads:on --mm:atomicArc -d:useMalloc`.

import std/[os, posix, strutils, tables]
import ../src/[rocaos_crypto, rocaos_store, rocaos_disk, rocaos_reader]

proc bytes(s: string): seq[byte] =
  for c in s: result.add(byte(c))

proc post(ds: RoCaosDiskStore, kind: GitObjectKind, content: seq[byte]): Digest256 =
  let res = ds.postGitObject256(kind, content)
  doAssert res.ok, res.err
  res.oid256

proc commit(ds: RoCaosDiskStore, i: int, parent: var Digest256, base: seq[byte]): Digest256 =
  ## One step of a linear history; returns the blob.
  var content = base
  content.add(bytes("step " & $i & "\n"))
  result = ds.post(gokBlob, content)
  var tree = bytes("100644 f\0")
  tree.add(result)
  let root = ds.post(gokTree, tree)
  var text = "tree " & oidHex(root) & "\n"
  if parent != default(Digest256): text.add("parent " & oidHex(parent) & "\n")
  text.add("author a <a> 0 +0000\ncommitter a <a> 0 +0000\n\nstep " & $i & "\n")
  parent = ds.post(gokCommit, bytes(text))
  doAssert ds.pinGitRef256("refs/heads/main", parent)

proc openStore(dir: string): RoCaosDiskStore =
  openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = 4096)

proc fingerprint(dir: string): OrderedTable[string, string] =
  for kind, path in walkDir(dir):
    if kind == pcFile: result[path] = readFile(path)
  result.sort(proc(a, b: (string, string)): int = cmp(a[0], b[0]))

proc flip(path: string, offset: int) =
  ## In place (same inode), one bit. Applying it twice restores the byte.
  let fd = posix.open(path.cstring, O_RDWR)
  doAssert fd >= 0, path
  var b: byte
  doAssert posix.pread(fd, addr b, 1, Off(offset)) == 1
  b = b xor 1
  doAssert posix.pwrite(fd, addr b, 1, Off(offset)) == 1
  discard posix.close(fd)

proc expectAt(rep: ScrubReport, kind: ScrubFailure, segId: uint32, offset: uint64,
              oid = default(Digest256)) =
  for f in rep.findings:
    if f.kind == kind and f.segId == segId and f.offset == offset and
       (oid == default(Digest256) or f.oid == oid):
      return
  doAssert false, "no " & $kind & " at " & $segId & ":" & $offset & " in " & $rep.findings

type Churn = tuple[r: RoCaosSnapshotReader, stop, scrubs, failures: ptr int]

proc scrubLoop(job: Churn) {.thread.} =
  {.cast(gcsafe).}:
    while atomicLoadN(job.stop, ATOMIC_RELAXED) == 0 or atomicLoadN(job.scrubs, ATOMIC_RELAXED) == 0:
      if not job.r.scrub().ok: atomicInc(job.failures[])
      if not scrubDir(job.r.storeDir).ok: atomicInc(job.failures[])
      atomicInc(job.scrubs[])

proc run() =
  let root = "/tmp/rocaos_scrub_backup_" & $getCurrentProcessId()
  removeDir(root)
  defer: removeDir(root)
  let dir = root / "store"
  var ds = openStore(dir)

  # Similar bodies, so that later blobs are stored as deltas.
  var base: seq[byte]
  for i in 0 ..< 60: base.add(bytes("line " & $i & " " & $(i * 7919) & "\n"))
  var head: Digest256
  var blobs: seq[Digest256]
  for i in 0 ..< 40: blobs.add(ds.commit(i, head, base))
  # Cell-backed payloads, one of them a multi-cell group, and a cell delta.
  doAssert ds.registerHandle("h", mrArgTreeCurry, 7'u32) != nil
  var body = bytes(repeat("cell payload ", 20))
  doAssert ds.putBulkOrGitDelta("h", "a", body, [70'u8, 1, 1, 1, 1], default(OverlayIPv6),
                                hlcTick = 1).ok
  body[100] = byte('X')
  doAssert ds.putBulkOrGitDelta("h", "a", body, [70'u8, 1, 1, 1, 1], default(OverlayIPv6),
                                hlcTick = 2).ok
  ds.writeIndexSnapshot()
  doAssert ds.activeSegmentIds().len >= 4

  # --- Intact store: both scrubs agree, and nothing on disk changes ---
  let before = fingerprint(dir)
  let pinned = openSnapshotReader(ds)
  let clean = pinned.scrub()
  doAssert clean.ok, $clean.findings
  let cleanDir = scrubDir(dir)
  doAssert cleanDir.ok, $cleanDir.findings
  doAssert cleanDir.recordsVerified == clean.recordsVerified and clean.recordsVerified >= 120
  doAssert clean.ridxChecked == clean.segmentsChecked - 1 and clean.cellsVerified > 0
  doAssert fingerprint(dir) == before

  # --- Bit flips, with exact coordinates, while the writer appends ---
  var deltaOid, plainOid: Digest256
  for oid in blobs:
    let meta = ds.packObjectLocs[oid]
    if meta.segId == ds.activeSegId: continue
    if isDeltaKind(meta.rpkKind): deltaOid = oid
    else: plainOid = oid
  doAssert deltaOid != default(Digest256) and plainOid != default(Digest256)

  var appended = 100
  proc check(path: string, at: int, kind: ScrubFailure, segId: uint32, offset: uint64,
             oid = default(Digest256)) =
    flip(path, at)
    let r = openSnapshotReader(ds)
    for i in 0 ..< 3: # the writer keeps committing, rolling included
      discard ds.commit(appended, head, base)
      inc appended
    let damaged = fingerprint(dir)
    for rep in [r.scrub(), scrubDir(dir)]:
      rep.expectAt(kind, segId, offset, oid)
      for f in rep.findings:
        doAssert f.segId == segId and f.offset == offset, "stray finding: " & $rep.findings
    doAssert fingerprint(dir) == damaged, "scrub changed the store"
    r.close()
    flip(path, at)

  for oid in [plainOid, deltaOid]:
    let meta = ds.packObjectLocs[oid]
    let slab = packSegmentPath(dir, meta.segId)
    check(slab, int(meta.offset) + PackHeaderBytes + 3, sfRecordChecksum, meta.segId,
          meta.offset, oid) # payload (delta bytecode for `deltaOid`)
    check(slab, int(meta.offset) + meta.recBytes - 1, sfRecordChecksum, meta.segId,
          meta.offset, oid) # tag
    check(slab, int(meta.offset), sfRecordHeader, meta.segId, meta.offset, oid)
    check(slab, int(meta.offset) + 9, sfRecordHeader, meta.segId, meta.offset, oid) # length
    # `.ridx`: the key, then the record's stored offset.
    let index = ridxPath(dir, meta.segId)
    let file = openRidx(index, meta.segId)
    let i = file.find(oid)
    doAssert i >= 0
    check(index, 1040 + i * 32 + 31, sfRidxEntry, meta.segId, meta.offset)
    check(index, 1040 + file.len * 32 + i * 52 + 7, sfRidxEntry, meta.segId, meta.offset, oid)
    check(index, int(getFileSize(index)) - 1, sfRidxChecksum, meta.segId,
          uint64(getFileSize(index)) - 32)
    check(index, 0, sfRidxHeader, meta.segId, 0)

  # A bit in a committed cell.
  var cellStart = high(uint64)
  for span in ds.canonicalCellSpans.values: cellStart = min(cellStart, span.startIdx)
  flip(dir / "cells.slab", int(cellStart) * 64 + 1)
  let cellDamage = scrubDir(dir)
  doAssert not cellDamage.ok
  for f in cellDamage.findings:
    doAssert f.segId == 0 and f.offset >= cellStart * 64 and f.offset < (cellStart + 19) * 64,
      $cellDamage.findings
  flip(dir / "cells.slab", int(cellStart) * 64 + 1)
  doAssert scrubDir(dir).ok
  pinned.close()

  # --- Hot backup mid-churn, across rollover and horizon GC ---
  ds.setCommitHorizon(8)
  var stop, scrubs, failures = 0
  let held = openSnapshotReader(ds)
  var thread: Thread[Churn]
  createThread(thread, scrubLoop, (held, addr stop, addr scrubs, addr failures))
  var clones: seq[tuple[path: string, head: Digest256]]
  for round in 0 ..< 4:
    for i in 0 ..< 25:
      discard ds.commit(appended, head, base)
      inc appended
    ds.advanceEpoch()
    discard ds.sweepGcStage1Tombstone()
    ds.advanceEpoch()
    ds.advanceEpoch()
    discard ds.sweepGcStage2Reclaim()
    discard ds.compactSparseSegments(0.9)
    let dst = root / ("backup" & $round)
    let stats = ds.hotBackup(dst)
    doAssert stats.filesLinked > 0 and stats.activeSegId == ds.activeSegId
    doAssert getFileSize(packSegmentPath(dst, stats.activeSegId)) == int64(stats.activeSegBytes)
    clones.add((dst, head))
  atomicStoreN(addr stop, 1, ATOMIC_RELAXED)
  joinThread(thread)
  doAssert scrubs > 0 and failures == 0, $(scrubs, failures)
  held.close()

  doAssertRaises(ValueError): discard ds.hotBackup(clones[0].path) # not empty
  doAssertRaises(ValueError): discard ds.hotBackup(dir / "inside")
  ds.close()

  # Every clone is the store at its own point in time, whatever happened to the source since.
  for (path, want) in clones:
    let rep = scrubDir(path)
    doAssert rep.ok, $rep.findings
    let copy = openStore(path)
    doAssert copy.getGitRef256("refs/heads/main").oid256 == want
    doAssert copy.lastRecovery.usedIndexSnapshot and not copy.lastRecovery.hadTruncation
    copy.verifyFullDiskContents()
    var extra = want
    discard copy.commit(9999, extra, base) # and writable
    copy.close()
  echo "[test_rocaos_scrub_backup] PASSED (", scrubs, " concurrent scrub rounds, ",
    clones.len, " hot backups)"

run()
