## One deterministic case per defect the power-cut soak found
## (`docs/POWERCUT_SOAK_VERIFICATION.md`).

import std/[algorithm, os, strutils, tables]
import ../src/[rocaos_crypto, rocaos_store, rocaos_disk, rocaos_reader]

proc bytes(s: string): seq[byte] =
  for c in s: result.add(byte(c))

proc openStore(dir: string): RoCaosDiskStore =
  openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = 8192)

proc fresh(name: string): string =
  result = getTempDir() / ("rocaos_soakreg_" & name & "_" & $getCurrentProcessId())
  removeDir(result)

proc image(dir: string): OrderedTable[string, string] =
  for kind, path in walkDir(dir):
    let name = extractFilename(path)
    if kind == pcFile and name != "rocaos.lock": result[name] = readFile(path)
  result.sort(proc(a, b: (string, string)): int = cmp(a[0], b[0]))

proc flip(path: string, at, bit: int) =
  var data = readFile(path)
  data[at] = char(ord(data[at]) xor (1 shl bit))
  writeFile(path, data)

proc post(ds: RoCaosDiskStore, kind: GitObjectKind, body: seq[byte]): Digest256 =
  let r = ds.postGitObject256(kind, body)
  doAssert r.ok, r.err
  r.oid256

proc noise(seed, len: int): seq[byte] =
  var i = 0
  while result.len < len:
    result.add(sha256Digest(bytes($seed & ":" & $i)))
    inc i
  result.setLen(len)

proc refusesUnchanged(dir: string) =
  let before = image(dir)
  doAssertRaises(RoCaosCorruptionError): openStore(dir).close()
  doAssert image(dir) == before, "refusing open changed the store"

# ---------------------------------------------------------------------------
# Replay over `index.snap` reads tree edges through delta chains
# ---------------------------------------------------------------------------

proc treeBody(blobs: openArray[Digest256]): seq[byte] =
  for i, oid in blobs:
    result.add(bytes("100644 a-rather-long-file-name-number-" & $i & "\0"))
    result.add(oid)

proc commitOn(ds: RoCaosDiskStore, name: string, tree: Digest256) =
  let c = ds.post(gokCommit, bytes("tree " & oidHex(tree) &
    "\nauthor a <a> 0 +0000\ncommitter a <a> 0 +0000\n\n" & name & "\n"))
  doAssert ds.pinGitRef256("refs/heads/" & name, c)

proc reclaim(ds: RoCaosDiskStore) =
  ds.advanceEpoch()
  discard ds.sweepGcStage1Tombstone()
  ds.advanceEpoch()
  ds.advanceEpoch()
  discard ds.sweepGcStage2Reclaim()

proc replayReadsChains(baseMovesBeforeSnapshot: bool) =
  ## A sealed tree stored as a delta against a tree that compaction moves. The WAL tail holds a
  ## GC sweep, so replay over the snapshot has to read the delta, wherever its base is by then.
  let dir = fresh("chain")
  defer: removeDir(dir); removeDir(dir & "_cut")
  var ds = openStore(dir)
  var blobs: seq[Digest256]
  for i in 0 ..< 8: blobs.add(ds.post(gokBlob, bytes("blob " & $i)))
  let base = ds.post(gokTree, treeBody(blobs))
  ds.commitOn("base", base)
  discard ds.post(gokBlob, noise(1, 6000)) # garbage that makes segment 1 sparse
  discard ds.rollPackSegment()
  blobs[3] = ds.post(gokBlob, bytes("edited"))
  let delta = ds.post(gokTree, treeBody(blobs))
  ds.commitOn("delta", delta)
  doAssert isDeltaKind(ds.packObjectLocs[delta].rpkKind)
  doAssert ds.packObjectLocs[delta].baseOid == base
  discard ds.rollPackSegment()
  ds.reclaim()

  if baseMovesBeforeSnapshot:
    # The snapshot sees the base hot in the active segment, which holds nothing it omits; that
    # segment is then compacted away.
    doAssert ds.compactSparseSegments(0.5).segmentsCompacted > 0
    let holder = ds.packObjectLocs[base].segId
    doAssert holder == ds.activeSegId
    ds.writeIndexSnapshot()
    ds.advanceEpoch()
    discard ds.sweepGcStage1Tombstone()
    discard ds.post(gokBlob, noise(2, 6000))
    discard ds.rollPackSegment()
    ds.reclaim()
    discard ds.compactSparseSegments(0.5)
    doAssert ds.packObjectLocs[base].segId != holder
  else:
    # The base is copied past the watermark of the snapshot taken just before.
    ds.writeIndexSnapshot()
    doAssert ds.compactSparseSegments(0.5).segmentsCompacted > 0
    ds.advanceEpoch()
    discard ds.sweepGcStage1Tombstone()
  ds.syncOrdered()
  copyDir(dir, dir & "_cut") # the files as a power cut would leave them
  ds.close()

  ds = openStore(dir & "_cut")
  doAssert ds.lastRecovery.usedIndexSnapshot and ds.lastRecovery.walRecordsReplayed > 0
  doAssert ds.getGitObject256(delta).content == treeBody(blobs)
  ds.verifyFullDiskContents()
  ds.close()

# ---------------------------------------------------------------------------
# A delta base that compaction moves twice (P19, docs/FORMAL_WAVE5_6_PROOFS.md finding 1)
# ---------------------------------------------------------------------------

proc wideTreeBody(blobs: openArray[Digest256]): seq[byte] =
  for i, oid in blobs:
    result.add(bytes("100644 f" & $(1000 + i) & "\0"))
    result.add(oid)

proc openWide(dir: string): RoCaosDiskStore =
  openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = 4'i64 shl 20,
                      syncEveryCommit = false)

proc reopensClean(dir: string, tree: Digest256, body: seq[byte]) =
  var ds = openWide(dir)
  doAssert ds.lastRecovery.usedIndexSnapshot
  doAssert ds.getGitObject256(tree).content == body
  ds.verifyFullDiskContents()
  ds.close()
  let rep = scrubDir(dir)
  doAssert rep.ok, $rep.findings

proc cutReopensClean(ds: RoCaosDiskStore, dir: string, tree: Digest256, body: seq[byte]) =
  ## The files as a power cut would leave them now.
  ds.syncOrdered()
  let cut = dir & "_cut"
  removeDir(cut)
  createDir(cut)
  for name, data in image(dir): writeFile(cut / name, data)
  reopensClean(cut, tree, body)

proc twiceMovedBase(reopenBetween: bool) =
  ## `compact -> GC -> compact` of the base of a delta tree that `index.snap` omits. With
  ## `reopenBetween` the second compaction runs in a process that learnt of the first by replay.
  let dir = fresh("twice")
  defer: removeDir(dir); removeDir(dir & "_cut")
  var ds = openWide(dir)
  var kids: seq[Digest256]
  for i in 0 ..< 60: kids.add(ds.post(gokBlob, bytes("blob " & $i)))
  discard ds.rollPackSegment()
  let base = ds.post(gokTree, wideTreeBody(kids))
  doAssert ds.pinGitRef256("refs/heads/base", base)
  discard ds.post(gokBlob, noise(1, 60_000)) # garbage that makes the segment sparse
  discard ds.rollPackSegment()
  kids[5] = kids[6]
  let body = wideTreeBody(kids)
  let delta = ds.post(gokTree, body)
  doAssert ds.pinGitRef256("refs/heads/main", delta)
  doAssert isDeltaKind(ds.packObjectLocs[delta].rpkKind)
  doAssert ds.packObjectLocs[delta].baseOid == base
  discard ds.rollPackSegment()
  ds.reclaim()
  ds.writeIndexSnapshot()
  doAssert ds.hotIndexEntries().cold > 0

  let first = ds.packObjectLocs[base].segId
  doAssert ds.compactSparseSegments(0.25).segmentsCompacted > 0
  let second = ds.packObjectLocs[base].segId
  doAssert second != first
  ds.cutReopensClean(dir, delta, body)
  if reopenBetween:
    ds.close()
    ds = openWide(dir)
    doAssert ds.lastRecovery.walRecordsReplayed > 0

  discard ds.sweepGcStage1Tombstone() # replaying this frame parses the omitted delta tree
  ds.cutReopensClean(dir, delta, body)
  discard ds.post(gokBlob, noise(2, 60_000))
  discard ds.rollPackSegment()
  ds.reclaim()
  doAssert ds.compactSparseSegments(0.25).segmentsCompacted > 0
  doAssert ds.packObjectLocs[base].segId != second
  doAssert ds.getGitObject256(delta).content == body
  ds.cutReopensClean(dir, delta, body)
  ds.close() # no new `index.snap`
  reopensClean(dir, delta, body)

proc repostedGhostBase(reopenBetween: bool) =
  ## The same hole without a second compaction: a reclaimed tree that an omitted delta tree still
  ## needs is posted again, which moves the base to a new record in a segment nobody recorded.
  let dir = fresh("repost")
  defer: removeDir(dir); removeDir(dir & "_cut")
  var ds = openWide(dir)
  var kids: seq[Digest256]
  for i in 0 ..< 60: kids.add(ds.post(gokBlob, bytes("blob " & $i)))
  discard ds.rollPackSegment()
  let baseBody = wideTreeBody(kids)
  let base = ds.post(gokTree, baseBody)
  # Keeps the segment of the old record occupied: unlinking it would write a newer snapshot.
  let keep = ds.post(gokBlob, noise(3, 60_000))
  doAssert ds.pinGitRef256("refs/heads/keep", ds.post(gokTree, wideTreeBody([keep])))
  discard ds.rollPackSegment()
  kids[5] = kids[6]
  let body = wideTreeBody(kids)
  let delta = ds.post(gokTree, body)
  doAssert ds.pinGitRef256("refs/heads/main", delta)
  doAssert ds.packObjectLocs[delta].baseOid == base
  discard ds.rollPackSegment()
  ds.reclaim()
  ds.writeIndexSnapshot()
  doAssert ds.hotIndexEntries().cold > 0

  let first = ds.packObjectLocs[base].segId
  discard ds.post(gokBlob, bytes("blob 5"))
  doAssert ds.post(gokTree, baseBody) == base
  let second = ds.packObjectLocs[base].segId
  doAssert second != first
  doAssert ds.pinGitRef256("refs/heads/base", base)
  discard ds.post(gokBlob, noise(4, 60_000))
  discard ds.rollPackSegment()
  if reopenBetween:
    ds.close()
    ds = openWide(dir)
    doAssert ds.lastRecovery.walRecordsReplayed > 0
  ds.reclaim()
  doAssert ds.compactSparseSegments(0.25).segmentsCompacted > 0
  doAssert ds.packObjectLocs[base].segId != second
  ds.cutReopensClean(dir, delta, body)
  ds.close()
  reopensClean(dir, delta, body)

# ---------------------------------------------------------------------------
# Damaged bytes
# ---------------------------------------------------------------------------

proc putCell(ds: RoCaosDiskStore, path: string, body: seq[byte], leaf: uint8) =
  doAssert ds.putBulkOrGitDelta("h", path, body, [70'u8, 1, 1, 1, leaf], default(OverlayIPv6),
                                hlcTick = 1).ok

proc scrubReportsTailOfSealedWal() =
  ## The last frame of an older WAL file cannot be a write in progress.
  let dir = fresh("wal")
  defer: removeDir(dir)
  var ds = openRoCaosDiskStore(dir, maxWalSegmentBytes = 4096)
  for i in 0 ..< 80: discard ds.post(gokBlob, bytes("wal " & $i))
  ds.close()
  let path = dir / walSegmentFileName(1)
  doAssert fileExists(dir / walSegmentFileName(2))
  let size = int(getFileSize(path))
  flip(path, size - 1, 0)
  let rep = scrubDir(dir)
  doAssert rep.findings.len == 1 and rep.findings[0].kind == sfWalFrame and
    rep.findings[0].segId == 1 and int(rep.findings[0].offset) < size, $rep.findings

proc damagedSealedHeaderKeepsIndex() =
  ## A segment with no key left out of `index.snap` (handle blobs stay hot) has only its slab to
  ## vouch for its `.ridx`, and open used to rebuild the index from the damaged header.
  let dir = fresh("ridx")
  defer: removeDir(dir)
  var ds = openStore(dir)
  discard ds.registerHandle("h", mrArgTreeCurry, 7'u32)
  ds.putCell("a", noise(3, 2000), 1)
  ds.putCell("b", noise(4, 2000), 2)
  discard ds.rollPackSegment()
  ds.writeIndexSnapshot()
  doAssert ds.hotIndexEntries().cold == 0
  ds.close()
  flip(dir / packSegmentFileName(1), 13, 0) # the id in the first record's header
  let before = image(dir)
  ds = openStore(dir)
  ds.close()
  doAssert image(dir) == before, "open rewrote files of a store with a damaged slab"
  doAssert not scrubDir(dir).ok

proc damagedCellUnderReplayedFrameIsRefused() =
  ## A commit after the snapshot reuses a cell from before it (a rotated head). A byte outside
  ## the alphabet there used to be an `AssertionDefect` out of open.
  let dir = fresh("rot")
  defer: removeDir(dir)
  var ds = openStore(dir)
  discard ds.registerHandle("h", mrArgTreeCurry, 7'u32)
  ds.putCell("a", bytes("shared"), 1)
  var at = 0'u64
  for span in ds.canonicalCellSpans.values: at = span.startIdx
  ds.writeIndexSnapshot()
  ds.putCell("b", bytes("shared"), 2)
  ds.close()
  flip(dir / "cells.slab", int(at) * 64, 7)
  refusesUnchanged(dir)

proc emptyWorkspacesShareAStepId() =
  ## Mounting an empty SHA-256 child replaced the pinned row of an empty SHA-1 child (and the
  ## reverse), after which the audit and `index.snap` rejected the other parent's mount.
  let dir = fresh("mount")
  defer: removeDir(dir)
  var ds = openStore(dir)
  for (id, sha1) in [("s0", true), ("s1", true), ("w0", false), ("w1", false)]:
    doAssert ds.createWorkspace(id, sha1).status == wosOk
  doAssert ds.mountWorkspaceSubhandle("s0", "m", "s1").status == wosOk
  doAssert ds.mountWorkspaceSubhandle("w0", "m", "w1").status == wosOk
  ds.verifyFullDiskContents()
  let ids = (ds.getWorkspaceStepId("s0"), ds.getWorkspaceStepId("w0"))
  for snapshot in [false, true]:
    ds.close(writeSnapshot = snapshot)
    ds = openStore(dir)
    doAssert ds.lastRecovery.usedIndexSnapshot == snapshot
    doAssert (ds.getWorkspaceStepId("s0"), ds.getWorkspaceStepId("w0")) == ids
    ds.verifyFullDiskContents()
    doAssert ds.checkpointWorkspaceTree("s0").ok and ds.checkpointWorkspaceTree("w0").ok
  ds.close()

replayReadsChains(baseMovesBeforeSnapshot = false)
replayReadsChains(baseMovesBeforeSnapshot = true)
twiceMovedBase(reopenBetween = false)
twiceMovedBase(reopenBetween = true)
repostedGhostBase(reopenBetween = false)
repostedGhostBase(reopenBetween = true)
damagedSealedHeaderKeepsIndex()
scrubReportsTailOfSealedWal()
damagedCellUnderReplayedFrameIsRefused()
emptyWorkspacesShareAStepId()
echo "  -> test_rocaos_soak_regressions PASS"
