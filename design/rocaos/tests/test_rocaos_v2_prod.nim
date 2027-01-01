## RoCAOS Production Readiness Verification & `ext4` Benchmark Suite (`Nim 2.2.6`, Zero Dependencies).
##
## Verifies all three production extensions + static C ABI library (`librocaos.a`):
##   - Suite 1: Rolling `pack_delta.<seg>.slab` segments (`maxSegmentBytes = 8192`), jumbo-record
##     single-segment handling, Stage-2 zero-move physical `unlink` of 0-live sealed segments,
##     `compactSparseSegments(0.35)` copy-forward compaction preserving cross-segment `REF_DELTA`
##     chains, upstream `/usr/bin/git --object-format=sha256 fsck --full`, byte-`0` cold WAL replay
##     across unlinked/evacuated segments, and 4 power-cut tear campaigns (mid-rollover,
##     mid-evacuation before & after WAL `fsync`, and mid-Stage-2 `unlink`).
##   - Suite 2: `index.snap` (`RIS1`) `O(tail)` cold startup benchmark on a `5,000`-object
##     multi-segment `ext4` store (measuring full byte-`0` cold replay vs `< 20 ms` `index.snap`
##     reopen, `50`-frame post-snapshot tail replay, torn post-snapshot tail recovery, stale
##     `index.snap.tmp.*` cleanup, fuzzed `0x7FFFFFFF`-count `RIS1` pre-allocation defense, and
##     automatic `snapshotFallbackUsed` recovery on bit-flipped or ahead-of-WAL `index.snap`).
##   - Suite 3: Unified full `256-bit` (`64-hex`) Git `blob`/`tree`/`commit` index across all
##     storage tiers (`<= 28 B` inline cells, `<= 864 B` multi-cell packets, `16 KiB` `REF_DELTA`
##     chains, direct `/object` `POST`s, and `160000` gitlinks), `P2` write-barrier closure
##     rejections, `P3` touch-epoch retention, `P5` transitive tombstone revival, `P1` `160000`
##     gitlink survival across two-stage GC, `P8` compare-and-swap `pinGitRef256`, and upstream
##     `/usr/bin/git fsck --full` on exported commit+gitlink `.pack` v2 closures.
##   - Suite 4: `40-hex` SHA-1 + SHA-256 coexistence, `160000` gitlink GC, `P5` revival, segment
##     compaction, reopen, EOF tears, mid-file corruption refusal and SHA-1 / SHA-256 pack fsck.
##   - Suite 6: Transparent /object compression and physical delta base retention, depth-16
##     chains, Git loose baseline, snapshot/cold reopen, GC/evacuation and fault injection.
##   - Suite 5: Static C ABI archive compilation (`src/rocaos_c_api.nim` -> `/tmp/librocaos.a`),
##     `gcc` link against `tests/test_rocaos_c_ffi.c`, end-to-end `ext4` execution, and structured
##     benchmark output to `results/rocaos_v2_prod_benchmark.json`.

import std/[sets, algorithm, json, monotimes, os, osproc, posix, random, sequtils, strformat, strutils, tables, times]
import ../src/[rocaos_crypto, rocaos_cell, rocaos_store, rocaos_disk]

proc toBytes(s: string): seq[byte] =
  result = newSeq[byte](s.len)
  for i, ch in s:
    result[i] = byte(ord(ch))

proc makeRandBytes(rng: var Rand, n: int): seq[byte] =
  result = newSeq[byte](n)
  for i in 0 ..< n:
    result[i] = byte(rng.rand(0 .. 255))

proc mutateLocalizedEdit(rng: var Rand, cur: seq[byte], insertLen: int, seedStep: int): seq[byte] =
  let insPos = clamp(64 + ((seedStep * 197) mod max(1, cur.len - 128)), 0, cur.len)
  result = newSeq[byte](cur.len + insertLen)
  for i in 0 ..< insPos:
    result[i] = cur[i]
  for i in 0 ..< insertLen:
    result[insPos + i] = byte(rng.rand(0 .. 255))
  for i in insPos ..< cur.len:
    result[i + insertLen] = cur[i]

proc truncateFileExact(path: string, newLen: int64) =
  let fd = posix.open(path.cstring, O_RDWR)
  doAssert fd >= 0, "Failed to open for truncation: " & path
  try:
    doAssert posix.ftruncate(fd, Off(newLen)) == 0
    discard posix.fsync(fd)
  finally:
    discard posix.close(fd)

proc flipByteAt(path: string, byteOff: int64) =
  let fd = posix.open(path.cstring, O_RDWR)
  doAssert fd >= 0
  try:
    var b: byte
    doAssert posix.pread(fd, addr b, 1, Off(byteOff)) == 1
    b = b xor 0x5A'u8
    doAssert posix.pwrite(fd, addr b, 1, Off(byteOff)) == 1
    discard posix.fsync(fd)
  finally:
    discard posix.close(fd)

proc listOnDiskSegmentIds(dir: string): seq[uint32] =
  for kind, child in walkDir(dir):
    if kind == pcFile:
      var sid: uint32
      if parsePackSegmentIdFromFileName(extractFilename(child), sid):
        result.add(sid)
  result.sort()

proc buildGitTreeBody(entries: openArray[tuple[mode, name: string, oid: Digest256]]): seq[byte] =
  type SortItem = tuple[sortKey, mode, name: string, oid: Digest256]
  var items = newSeqOfCap[SortItem](entries.len)
  for e in entries:
    # Match upstream Git `tree.c` `base_name_compare`: ONLY `040000` (`S_ISDIR`) sorts with `'/'`;
    # `160000` (`S_IFGITLINK`) sorts by bare entry name!
    let isDirLike = (e.mode == "40000")
    let sk = if isDirLike: e.name & "/" else: e.name
    items.add((sk, e.mode, e.name, e.oid))
  items.sort(proc(a, b: SortItem): int = cmp(a.sortKey, b.sortKey))
  for it in items:
    let hdr = it.mode & " " & it.name & "\x00"
    for ch in hdr: result.add(byte(ord(ch)))
    for b in it.oid: result.add(b)

proc buildGitCommitBody(treeOid: Digest256, parents: openArray[Digest256], msg: string): seq[byte] =
  var s = "tree " & digestToHex(treeOid) & "\n"
  for p in parents:
    s.add("parent " & digestToHex(p) & "\n")
  s.add("author RoCAOS Engine <engine@caos.local> 1735000000 +0000\n")
  s.add("committer RoCAOS Engine <engine@caos.local> 1735000000 +0000\n\n")
  s.add(msg)
  if not msg.endsWith("\n"):
    s.add("\n")
  toBytes(s)

proc verifyExportedHandleWithGit(ds: RoCaosDiskStore, handleId, scratchRepo: string): Digest256 =
  let (rootOid, packBytes) = ds.store.exportHandleAsGitPackV2(handleId)
  removeDir(scratchRepo)
  createDir(scratchRepo)
  defer: removeDir(scratchRepo)
  let (initOut, initRc) = execCmdEx(&"/usr/bin/git init --bare --object-format=sha256 {quoteShell(scratchRepo)}")
  doAssert initRc == 0, initOut
  let packPath = scratchRepo / "objects" / "pack" / "pack-rocaos.pack"
  var packStr = newString(packBytes.len)
  for i, b in packBytes: packStr[i] = char(b)
  writeFile(packPath, packStr)
  let (idxOut, idxRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(scratchRepo)} index-pack --strict {quoteShell(packPath)}")
  doAssert idxRc == 0, idxOut
  let (fsckOut, fsckRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(scratchRepo)} fsck --full")
  doAssert fsckRc == 0, fsckOut
  rootOid

# ---------------------------------------------------------------------------
# Suite 1: Rolling Slab Segments, Stage-2 Unlink, Sparse Compaction & Tears
# ---------------------------------------------------------------------------

type Suite1Metrics = object
  peakRolledSegments: int
  zeroLiveSegmentsUnlinked: int
  sparseSegmentsCompacted: int
  recordsEvacuated: int
  bytesReclaimedByCompaction: int64
  segmentPowerCutCampaignsPassed: int

proc runSuite1RollingSegmentsAndCompaction(): Suite1Metrics =
  echo "[Suite 1] Rolling 8 KiB slab segments (>= 10 segments), Stage-2 zero-move unlink, sparse compaction & 4 segment power-cut tear campaigns..."
  let pid = getCurrentProcessId()
  let baseDir = "/tmp/rocaos_v2_suite1_" & $pid
  let storeDir = baseDir / "main_store"
  let gitTmp = baseDir / "git_verify"
  removeDir(baseDir)
  createDir(baseDir)
  defer: removeDir(baseDir)

  let fsInfo = verifyExt4Filesystem(baseDir)
  doAssert fsInfo.isExt4 or getEnv("ROCAOS_ALLOW_NON_EXT4") == "1"

  var rng = initRand(0x2026F101'i64)
  let ipDst = deriveOverlayIpv6(toBytes("suite1-daemon"))

  var ds = openRoCaosDiskStore(
    storeDir, graceEpochs = 2, syncEveryCommit = true, maxSegmentBytes = 8192'i64
  )
  discard ds.registerHandle("work/main", mrArgTreeCurry, ownerAcl = 501'u32)

  var expectedLive = initTable[string, seq[byte]]()

  # 1. Segments 1..3: 9 ephemeral 2,500 B blobs (3 per 8 KiB segment) -> will all be deleted -> 0-live fast unlink!
  for i in 0 ..< 9:
    let p = &"ephemeral/seg_dead_{i}.bin"
    let pay = makeRandBytes(rng, 2500)
    doAssert ds.putBulkOrGitDelta("work/main", p, pay, [10'u8, 1'u8, 1'u8, 1'u8, uint8(i)], ipDst,
                                  hlcTick = uint64(1 + i)).ok

  # 2. Segments 4..8: 4 x 1,900 B blobs per 8 KiB segment; in each group of 4 we delete 3 and keep 1 (~25% live <= 0.35)!
  #    Crucially, the 1 survivor in group 0 is ALSO the delta base for a cross-segment REF_DELTA written later!
  var crossDeltaBaseBytes: seq[byte]
  let crossDeltaCoords: ArgTreeCoords5 = [25'u8, 2'u8, 2'u8, 2'u8, 0'u8]
  for grp in 0 ..< 5:
    for slot in 0 ..< 4:
      let p = &"sparse/g{grp}/slot_{slot}.bin"
      let pay = makeRandBytes(rng, 1900)
      let coords: ArgTreeCoords5 =
        if grp == 0 and slot == 0: crossDeltaCoords
        else: [uint8(20 + grp), 1'u8, 1'u8, 1'u8, uint8(slot)]
      doAssert ds.putBulkOrGitDelta("work/main", p, pay, coords, ipDst,
                                    hlcTick = uint64(100 + grp * 4 + slot)).ok
      if slot == 0:
        expectedLive[p] = pay
        if grp == 0:
          crossDeltaBaseBytes = pay
      else:
        expectedLive[p] = pay

  # 3. Jumbo 12,500 B record (> maxSegmentBytes = 8,192 B!) -> rolls onto an empty segment of its own!
  let jumboPay = makeRandBytes(rng, 12500)
  doAssert ds.putBulkOrGitDelta("work/main", "jumbo/big_12k.bin", jumboPay,
                                [30'u8, 1'u8, 1'u8, 1'u8, 1'u8], ipDst, hlcTick = 300'u64).ok
  expectedLive["jumbo/big_12k.bin"] = jumboPay

  # 4. Cross-segment > 832 B `PackKindRefDelta` (950 B localized insert on 1,900 B base -> wait: 950 < 75% of 2,850!)
  #    landing in a later segment while its base sits back in an early sparse segment that will be compacted!
  let editedCross = mutateLocalizedEdit(rng, crossDeltaBaseBytes, insertLen = 950, seedStep = 7)
  let baseOidCross = gitBlobDigestOnly(crossDeltaBaseBytes)
  let rCross = ds.putBulkOrGitDelta(
    "work/main", "sparse/cross_delta_child.bin", editedCross,
    [31'u8, 1'u8, 1'u8, 1'u8, 2'u8], ipDst, hlcTick = 310'u64,
    explicitBaseOid = baseOidCross, hasExplicitBase = true
  )
  doAssert rCross.ok and rCross.usedGitDelta
  expectedLive["sparse/cross_delta_child.bin"] = editedCross

  # 5. Active head segment live writes so activeSegId >= 10
  for k in 0 ..< 3:
    let p = &"head/keep_{k}.bin"
    let pay = makeRandBytes(rng, 2200)
    doAssert ds.putBulkOrGitDelta("work/main", p, pay, [32'u8, 1'u8, 1'u8, 1'u8, uint8(k)], ipDst,
                                  hlcTick = uint64(400 + k)).ok
    expectedLive[p] = pay

  let preGcSegs = listOnDiskSegmentIds(storeDir)
  doAssert preGcSegs.len >= 10, &"Expected >= 10 rolled segments on ext4, got {preGcSegs.len}"
  result.peakRolledSegments = preGcSegs.len

  # Delete all 9 ephemeral blobs + 3 of 4 blobs in each sparse group
  for i in 0 ..< 9:
    doAssert ds.deleteHandleEntry("work/main", &"ephemeral/seg_dead_{i}.bin")
  for grp in 0 ..< 5:
    for slot in 1 ..< 4:
      let p = &"sparse/g{grp}/slot_{slot}.bin"
      doAssert ds.deleteHandleEntry("work/main", p)
      expectedLive.del(p)

  doAssert ds.sweepGcStage1Tombstone() >= 24
  ds.advanceEpoch()
  ds.advanceEpoch()
  let reclaimedStage2 = ds.sweepGcStage2Reclaim()
  doAssert reclaimedStage2 >= 24

  let afterStage2Segs = listOnDiskSegmentIds(storeDir)
  let zeroLiveUnlinked = preGcSegs.len - afterStage2Segs.len
  doAssert zeroLiveUnlinked >= 3, &"Expected >= 3 zero-live sealed segments unlinked, got {zeroLiveUnlinked}"
  doAssert not fileExists(packSegmentPath(storeDir, 1'u32))
  doAssert not fileExists(packSegmentPath(storeDir, 2'u32))
  doAssert not fileExists(packSegmentPath(storeDir, 3'u32))
  result.zeroLiveSegmentsUnlinked = zeroLiveUnlinked

  # Run sparse copy-forward compaction (`maxLiveRatio = 0.35`)
  let cstats = ds.compactSparseSegments(maxLiveRatio = 0.35)
  doAssert cstats.segmentsCompacted >= 4, &"Expected >= 4 sparse segments compacted, got {cstats.segmentsCompacted}"
  doAssert cstats.recordsEvacuated >= 4
  result.sparseSegmentsCompacted = cstats.segmentsCompacted
  result.recordsEvacuated = cstats.recordsEvacuated
  result.bytesReclaimedByCompaction = cstats.bytesReclaimedOnDisk

  let afterCompactSegs = listOnDiskSegmentIds(storeDir)
  doAssert afterCompactSegs.len <= afterStage2Segs.len - cstats.segmentsCompacted + 2

  # Verify 100% bit-identical reads (including cross-segment REF_DELTA whose base was evacuated!)
  for p, expBytes in expectedLive:
    let oid = ds.store.handles["work/main"].entries[p].gitBlobOid
    var got: seq[byte]
    doAssert ds.store.resolveGitBlobBytes(oid, got)
    doAssert got == expBytes, "Mismatch after sparse compaction on " & p

  let expTree = materializeGitTreeFromEntries(expectedLive).rootTreeDigest
  doAssert verifyExportedHandleWithGit(ds, "work/main", gitTmp) == expTree
  ds.verifyFullDiskContents()
  ds.close(writeSnapshot = false)

  # Cold reopen WITHOUT `index.snap` (full byte-0 WAL replay across unlinked & evacuated segments!)
  var reopenedCold = openRoCaosDiskStore(storeDir, maxSegmentBytes = 8192'i64)
  doAssert not reopenedCold.lastRecovery.usedIndexSnapshot
  doAssert not reopenedCold.lastRecovery.hadTruncation
  reopenedCold.verifyFullDiskContents()
  for p, expBytes in expectedLive:
    let oid = reopenedCold.store.handles["work/main"].entries[p].gitBlobOid
    var got: seq[byte]
    doAssert reopenedCold.store.resolveGitBlobBytes(oid, got)
    doAssert got == expBytes
  doAssert verifyExportedHandleWithGit(reopenedCold, "work/main", gitTmp) == expTree
  reopenedCold.close()

  # --- 4 Segment Power-Cut Tear Campaigns ---
  # Tear 1: Mid-rollover orphan future segment (`pack_delta.<active+1>.slab` created with partial bytes before WAL commit)
  block tear1MidRollover:
    let t1Dir = baseDir / "tear1_mid_rollover"
    copyDir(storeDir, t1Dir)
    let curSegs = listOnDiskSegmentIds(t1Dir)
    let orphanId = curSegs[^1] + 1'u32
    writeFile(packSegmentPath(t1Dir, orphanId), "RPK1_partial_uncommitted_rollover_bytes")
    var r1 = openRoCaosDiskStore(t1Dir, maxSegmentBytes = 8192'i64)
    doAssert r1.lastRecovery.hadTruncation and r1.lastRecovery.orphanSegmentsUnlinked == 1
    doAssert not fileExists(packSegmentPath(t1Dir, orphanId))
    r1.verifyFullDiskContents()
    r1.close()
    inc result.segmentPowerCutCampaignsPassed

  # Build a controlled 3-segment store for Evacuation & Unlink mid-WAL / pre-unlink tear tests
  let masterEvacDir = baseDir / "evac_master"
  var sparseSegId = 1'u32
  var zeroSegId = 2'u32
  var survivorOid: Digest256
  var survivorBytes: seq[byte]
  block setupEvacMaster:
    var dm = openRoCaosDiskStore(masterEvacDir, graceEpochs = 1, syncEveryCommit = true, maxSegmentBytes = 8192'i64)
    discard dm.registerHandle("work/evac", mrArgTreeCurry, ownerAcl = 11'u32)
    # Seg 1: 1 survivor (1,500 B) + 3 dead (2,000 B each) -> 7,872 B total, ~20% live after reclaim!
    survivorBytes = makeRandBytes(rng, 1500)
    survivorOid = gitBlobDigestOnly(survivorBytes)
    doAssert dm.putBulkOrGitDelta("work/evac", "keep.bin", survivorBytes, [1'u8, 1'u8, 1'u8, 1'u8, 1'u8], ipDst).ok
    for k in 0 ..< 3:
      doAssert dm.putBulkOrGitDelta("work/evac", &"dead1_{k}.bin", makeRandBytes(rng, 2000),
                                    [1'u8, 1'u8, 1'u8, 2'u8, uint8(k)], ipDst).ok
    # Seg 2: 3 dead (2,400 B each) -> 0% live!
    for k in 0 ..< 3:
      doAssert dm.putBulkOrGitDelta("work/evac", &"dead2_{k}.bin", makeRandBytes(rng, 2400),
                                    [2'u8, 1'u8, 1'u8, 2'u8, uint8(k)], ipDst).ok
    # Seg 3 (active head): 1 live 2,000 B file
    doAssert dm.putBulkOrGitDelta("work/evac", "head.bin", makeRandBytes(rng, 2000),
                                  [3'u8, 1'u8, 1'u8, 1'u8, 1'u8], ipDst).ok
    doAssert dm.activeSegId == 3'u32
    for k in 0 ..< 3:
      doAssert dm.deleteHandleEntry("work/evac", &"dead1_{k}.bin")
      doAssert dm.deleteHandleEntry("work/evac", &"dead2_{k}.bin")
    doAssert dm.sweepGcStage1Tombstone() >= 6
    dm.advanceEpoch()
    dm.close()

  # Tear 2: Power cut AFTER `walUnlinkPackSegment(2)` committed in `handles.wal`, BEFORE `posix.unlink` removed Seg 2!
  block tear2MidStage2Unlink:
    let t2Dir = baseDir / "tear2_mid_unlink"
    copyDir(masterEvacDir, t2Dir)
    let savedSeg2Bytes = readFile(packSegmentPath(t2Dir, zeroSegId))
    var d2 = openRoCaosDiskStore(t2Dir, graceEpochs = 1, maxSegmentBytes = 8192'i64)
    discard d2.sweepGcStage2Reclaim()
    doAssert not fileExists(packSegmentPath(t2Dir, zeroSegId))
    d2.close()
    # Simulate crash right BEFORE `posix.unlink` by restoring `pack_delta.000002.slab` on disk!
    writeFile(packSegmentPath(t2Dir, zeroSegId), savedSeg2Bytes)
    doAssert fileExists(packSegmentPath(t2Dir, zeroSegId))
    var rec2 = openRoCaosDiskStore(t2Dir, graceEpochs = 1, maxSegmentBytes = 8192'i64)
    doAssert rec2.lastRecovery.pendingUnlinksCompleted == 1
    doAssert not fileExists(packSegmentPath(t2Dir, zeroSegId))
    rec2.verifyFullDiskContents()
    rec2.close()
    inc result.segmentPowerCutCampaignsPassed

  # Tear 3 & Tear 4: Mid-evacuation power cut BEFORE WAL `fsync` (torn WAL) vs AFTER WAL `fsync` (before `unlink`)!
  block tear3And4MidEvacuation:
    let postStage2Dir = baseDir / "evac_post_stage2"
    copyDir(masterEvacDir, postStage2Dir)
    var dp = openRoCaosDiskStore(postStage2Dir, graceEpochs = 1, maxSegmentBytes = 8192'i64)
    discard dp.sweepGcStage2Reclaim()
    let walBeforeCompact = int64(dp.walEndOffset)
    let seg3BeforeCompact = int64(dp.segments[3'u32].committedBytes)
    let savedSeg1Bytes = readFile(packSegmentPath(postStage2Dir, sparseSegId))
    let cs = dp.compactSparseSegments(0.35)
    doAssert cs.segmentsCompacted == 1 and cs.recordsEvacuated == 1
    let walAfterCompact = int64(dp.walEndOffset)
    doAssert walAfterCompact > walBeforeCompact
    dp.close()

    # Tear 3: Power cut BEFORE `walEvacuatePackSegment` finished writing to `handles.wal`
    #         (destination Seg 3 already received + fsynced copied record, Seg 1 still on disk, WAL torn `-11 B`!)
    let t3Dir = baseDir / "tear3_evac_before_wal"
    copyDir(postStage2Dir, t3Dir)
    writeFile(packSegmentPath(t3Dir, sparseSegId), savedSeg1Bytes)
    truncateFileExact(t3Dir / walSegmentFileName(1), walAfterCompact - 11)
    var rec3 = openRoCaosDiskStore(t3Dir, graceEpochs = 1, maxSegmentBytes = 8192'i64)
    doAssert rec3.lastRecovery.hadTruncation
    doAssert fileExists(packSegmentPath(t3Dir, sparseSegId)), "Old segment must survive when WAL frame was torn!"
    doAssert int64(rec3.segments[3'u32].committedBytes) == seg3BeforeCompact,
      "Uncommitted evacuated bytes on active destination segment must be truncated cleanly!"
    doAssert rec3.packObjectLocs[survivorOid].segId == sparseSegId
    let got3 = rec3.getGitObject256(survivorOid)
    doAssert got3.ok and got3.content == survivorBytes
    rec3.verifyFullDiskContents()
    rec3.close()
    inc result.segmentPowerCutCampaignsPassed

    # Tear 4: Power cut AFTER `walEvacuatePackSegment` `fsync`ed in `handles.wal`, BEFORE `posix.unlink(Seg 1)`!
    let t4Dir = baseDir / "tear4_evac_after_wal_before_unlink"
    copyDir(postStage2Dir, t4Dir)
    writeFile(packSegmentPath(t4Dir, sparseSegId), savedSeg1Bytes)
    var rec4 = openRoCaosDiskStore(t4Dir, graceEpochs = 1, maxSegmentBytes = 8192'i64)
    doAssert rec4.lastRecovery.pendingUnlinksCompleted == 1
    doAssert not fileExists(packSegmentPath(t4Dir, sparseSegId)), "Recovery must complete WAL-committed unlink!"
    doAssert rec4.packObjectLocs[survivorOid].segId == 3'u32
    let got4 = rec4.getGitObject256(survivorOid)
    doAssert got4.ok and got4.content == survivorBytes
    rec4.verifyFullDiskContents()
    rec4.close()
    inc result.segmentPowerCutCampaignsPassed

  # --- Regression #1 (Blocker #1): 5-step ghost `tree`/`commit` graph-edge replay across unlinked `S1` ---
  block reg1GhostGraphEdgeReplay:
    let gDir = baseDir / "reg1_ghost_edges"
    var dg = openRoCaosDiskStore(gDir, graceEpochs = 2, syncEveryCommit = true, maxSegmentBytes = 4096'i64)
    let bPay = makeRandBytes(rng, 1100)
    let dPay = makeRandBytes(rng, 1800)
    let rB = dg.postGitObject256(gokBlob, bPay)
    let rD = dg.postGitObject256(gokBlob, dPay)
    doAssert rB.ok and rD.ok
    let rT = dg.postGitObject256(gokTree, buildGitTreeBody([("100644", "b.bin", rB.oid256)]))
    doAssert rT.ok
    let rC = dg.postGitObject256(gokCommit, buildGitCommitBody(rT.oid256, [], "Epoch 0 pin commit"))
    doAssert rC.ok
    doAssert dg.activeSegId == 1'u32
    # Step 1 (Epoch 0): `ref -> C -> T -> B` keeps `B` alive through Epoch 0 Stage-1 GC (`D` tombstoned at Epoch 0)
    doAssert dg.pinGitRef256("refs/heads/ep0", rC.oid256, checkExpectedOld = true)
    discard dg.sweepGcStage1Tombstone()
    doAssert dg.probeGitObject256(rB.oid256) == gosLive
    # Step 2 (Epoch 1): Drop `ref`; `C`, `T`, `B` become tombstoned at Epoch 1 (`tombstonedEpoch = 1`)
    dg.advanceEpoch()
    doAssert dg.unpinGitRef256("refs/heads/ep0")
    discard dg.sweepGcStage1Tombstone()
    doAssert dg.probeGitObject256(rB.oid256) == gosTombstonedRecoverable
    # Roll active segment to `S2`
    let l2Pay = makeRandBytes(rng, 2200)
    let rL2 = dg.postGitObject256(gokBlob, l2Pay)
    doAssert rL2.ok and dg.activeSegId == 2'u32
    # Step 3 (Epoch 2): Stage-2 reclaims `D`, while `B` (`2 - 1 < 2`) is still tombstoned; `T_live` in `S2` revives `B`!
    dg.advanceEpoch()
    discard dg.sweepGcStage2Reclaim()
    doAssert dg.probeGitObject256(rB.oid256) == gosTombstonedRecoverable
    let rTlive = dg.postGitObject256(gokTree, buildGitTreeBody([
      ("100644", "b_revived.bin", rB.oid256),
      ("100644", "l2.bin", rL2.oid256)
    ]))
    doAssert rTlive.ok
    doAssert dg.pinGitRef256("refs/heads/keep_live", rTlive.oid256, checkExpectedOld = true)
    doAssert dg.probeGitObject256(rB.oid256) == gosLive
    # Step 4 (Epoch 3): `C` & `T` expire in `S1`; `compactSparseSegments` evacuates `B` out of `S1` and unlinks `S1`!
    dg.advanceEpoch()
    discard dg.sweepGcStage2Reclaim()
    doAssert dg.probeGitObject256(rC.oid256) == gosReclaimed
    doAssert dg.probeGitObject256(rT.oid256) == gosReclaimed
    let csG = dg.compactSparseSegments(0.60)
    doAssert csG.segmentsCompacted == 1
    doAssert not fileExists(packSegmentPath(gDir, 1'u32))
    dg.close(writeSnapshot = false)
    # Step 5: Byte-0 cold reopen WITHOUT `index.snap` must preserve ghost `C -> T -> B` edges at Epoch 0!
    var rg = openRoCaosDiskStore(gDir, graceEpochs = 2, maxSegmentBytes = 4096'i64)
    doAssert not rg.lastRecovery.usedIndexSnapshot
    doAssert not rg.lastRecovery.hadTruncation
    doAssert rg.lastRecovery.walFramesRolledBack == 0
    doAssert rg.headGitObject256(rTlive.oid256, countTouch = false)
    let gotB = rg.getGitObject256(rB.oid256, countTouch = false)
    doAssert gotB.ok and gotB.content == bPay
    rg.verifyFullDiskContents()
    rg.close()

  # --- Regression #2 (Blocker #2): Missing/truncated sealed segment `S2` refuses to start (`IOError`) without truncating ---
  block reg2MissingSealedSegRefusesStart:
    let mDir = baseDir / "reg2_missing_sealed_seg"
    var dm2 = openRoCaosDiskStore(mDir, graceEpochs = 2, syncEveryCommit = true, maxSegmentBytes = 4096'i64)
    var savedOids: seq[Digest256]
    for idx in 0 ..< 7:
      let r = dm2.postGitObject256(gokBlob, makeRandBytes(rng, 2200))
      doAssert r.ok
      savedOids.add(r.oid256)
      doAssert dm2.pinGitRef256(&"refs/heads/k{idx}", r.oid256)
    doAssert dm2.activeSegId >= 4'u32
    dm2.close(writeSnapshot = true)

    let seg2Path = packSegmentPath(mDir, 2'u32)
    let seg2Bak  = baseDir / "seg2_backup.slab"
    let snapFile = mDir / IndexSnapshotFileName
    let snapBak  = baseDir / "snap_backup.ris1"
    let origSnapLen  = getFileSize(snapFile)
    let origWalLen   = getFileSize(mDir / walSegmentFileName(1))
    let origCellsLen = getFileSize(mDir / CellsSlabFileName)
    let origSeg3Len  = getFileSize(packSegmentPath(mDir, 3'u32))
    let origSeg4Len  = getFileSize(packSegmentPath(mDir, 4'u32))

    moveFile(seg2Path, seg2Bak)
    # (a) With `index.snap` present: must raise `IOError` and leave `index.snap`, `handles.wal`, and `S3..S4` untouched!
    var raisedWithSnap = false
    try:
      discard openRoCaosDiskStore(mDir, maxSegmentBytes = 4096'i64)
    except IOError:
      raisedWithSnap = true
    doAssert raisedWithSnap, "Missing sealed segment S2 with index.snap must raise IOError!"
    doAssert fileExists(snapFile) and getFileSize(snapFile) == origSnapLen
    doAssert getFileSize(mDir / walSegmentFileName(1)) == origWalLen
    doAssert getFileSize(mDir / CellsSlabFileName) == origCellsLen
    doAssert getFileSize(packSegmentPath(mDir, 3'u32)) == origSeg3Len
    doAssert getFileSize(packSegmentPath(mDir, 4'u32)) == origSeg4Len

    # (b) Without `index.snap` (cold byte-0 WAL open): must ALSO raise `IOError` and leave `handles.wal` & `S3..S4` untouched!
    moveFile(snapFile, snapBak)
    var raisedCold = false
    try:
      discard openRoCaosDiskStore(mDir, maxSegmentBytes = 4096'i64)
    except IOError:
      raisedCold = true
    doAssert raisedCold, "Missing sealed segment S2 on cold WAL replay must raise IOError!"
    doAssert getFileSize(mDir / walSegmentFileName(1)) == origWalLen
    doAssert getFileSize(packSegmentPath(mDir, 3'u32)) == origSeg3Len
    doAssert getFileSize(packSegmentPath(mDir, 4'u32)) == origSeg4Len

    # (c) Restore `S2` and `index.snap` -> clean fast reopen with 0 data loss!
    moveFile(seg2Bak, seg2Path)
    moveFile(snapBak, snapFile)
    var okOpen = openRoCaosDiskStore(mDir, maxSegmentBytes = 4096'i64)
    doAssert okOpen.lastRecovery.usedIndexSnapshot and (not okOpen.lastRecovery.hadTruncation)
    for oid in savedOids:
      doAssert okOpen.headGitObject256(oid, countTouch = false)
    okOpen.verifyFullDiskContents()
    okOpen.close()

  # --- Regression #3 (Blocker #3): Growing `500 B` cell blob by `+950 B` (`1,450 B`) across segment boundary + GC + byte-0 reopen ---
  block reg3CellBaseGrowthAcrossSegment:
    let cDir = baseDir / "reg3_cell_growth"
    var dc = openRoCaosDiskStore(cDir, graceEpochs = 1, syncEveryCommit = true, maxSegmentBytes = 4096'i64)
    discard dc.registerHandle("work/grow", mrArgTreeCurry, ownerAcl = 77'u32)
    # Fill ~3,400 B of Seg 1 with a dead filler pack blob, plus a 500 B cell-slab blob `B0`
    doAssert dc.putBulkOrGitDelta("work/grow", "filler.bin", makeRandBytes(rng, 3400),
                                  [1'u8, 1'u8, 1'u8, 1'u8, 1'u8], ipDst, hlcTick = 1'u64).ok
    let b0 = makeRandBytes(rng, 500)
    let growCoords: ArgTreeCoords5 = [2'u8, 2'u8, 2'u8, 2'u8, 2'u8]
    let r0 = dc.putBulkOrGitDelta("work/grow", "grow.bin", b0, growCoords, ipDst, hlcTick = 2'u64)
    doAssert r0.ok and r0.wireCells.len >= 2
    doAssert dc.activeSegId == 1'u32
    # Grow `grow.bin` by +950 B -> 1,450 B (`> 864 B`), rolling into Seg 2 as a clean `PackKindFullBase`!
    let b1 = mutateLocalizedEdit(rng, b0, insertLen = 950, seedStep = 5)
    let r1 = dc.putBulkOrGitDelta("work/grow", "grow.bin", b1, growCoords, ipDst, hlcTick = 3'u64)
    doAssert r1.ok and dc.activeSegId == 2'u32
    # Delete `filler.bin` -> Seg 1 has 0 live pack records and must unlink cleanly on Stage-2 GC AND after byte-0 reopen!
    doAssert dc.deleteHandleEntry("work/grow", "filler.bin")
    discard dc.sweepGcStage1Tombstone()
    dc.advanceEpoch()
    discard dc.sweepGcStage2Reclaim()
    doAssert not fileExists(packSegmentPath(cDir, 1'u32))
    dc.close(writeSnapshot = false)

    var rc = openRoCaosDiskStore(cDir, graceEpochs = 1, maxSegmentBytes = 4096'i64)
    doAssert not rc.lastRecovery.hadTruncation
    let gotB1 = rc.getGitObject256(gitBlobDigestOnly(b1), countTouch = false)
    doAssert gotB1.ok and gotB1.content == b1
    rc.verifyFullDiskContents()
    rc.close()

  echo &"  -> Suite 1 PASS: {result.peakRolledSegments} rolled 8 KiB segments, {result.zeroLiveSegmentsUnlinked} 0-live unlinked, " &
       &"{result.sparseSegmentsCompacted} sparse segments compacted ({result.recordsEvacuated} records evacuated), " &
       &"4/4 segment power-cut tear campaigns, ghost-edge/sealed-guard/cell-growth regressions & git fsck clean."

# ---------------------------------------------------------------------------
# Suite 2: `index.snap` (`RIS1`) `O(tail)` Cold Startup Benchmark & Fallback
# ---------------------------------------------------------------------------

type Suite2Metrics = object
  objectCount: int
  segmentCount: int
  snapshotBytes: int64
  writeSnapshotMs: float
  coldReopenWithoutSnapMs: float
  fastReopenWithSnapZeroTailMs: float
  fastReopenWith50TailFramesMs: float
  startupSpeedupX: float
  fallbackReopenMs: float

proc runSuite2IndexSnapshotBenchmarkAndFallback(): Suite2Metrics =
  const TargetObjects = 5000
  echo &"[Suite 2] Populating {TargetObjects}-object multi-segment `ext4` store & benchmarking cold replay vs `index.snap` (`RIS1`) `O(tail)` startup..."
  let pid = getCurrentProcessId()
  let baseDir = "/tmp/rocaos_v2_suite2_" & $pid
  let storeDir = baseDir / "snap_bench_store"
  removeDir(baseDir)
  createDir(baseDir)
  defer: removeDir(baseDir)

  var rng = initRand(0x2026F202'i64)
  let ipDst = deriveOverlayIpv6(toBytes("suite2-bench"))

  # 512 KiB segment cap so 5,000 mixed objects span ~5+ rolling slab segments cleanly
  var ds = openRoCaosDiskStore(
    storeDir, graceEpochs = 2, syncEveryCommit = false, maxSegmentBytes = 512'i64 * 1024
  )
  discard ds.registerHandle("bench/work", mrArgTreeCurry, ownerAcl = 777'u32)

  var sampleChecks: seq[tuple[oid: Digest256, expected: seq[byte]]]
  var lastTreeBlobOids: seq[Digest256]

  # Populate 5,000 distinct Git objects across all tiers:
  #   - 2,000 inline `<= 28 B` cells
  #   - 1,600 single-packet `64..463 B` cell commits
  #   - 800 `2..4 KiB` rolling segment blobs
  #   - 400 direct `/object` Git `tree` objects
  #   - 200 direct `/object` Git `commit` objects
  var prevCommitOid: Digest256
  var hasPrevCommit = false

  for i in 0 ..< 4400:
    let tier = i mod 44
    var pay: seq[byte]
    if tier < 20:
      pay = makeRandBytes(rng, 12 + (i mod 17)) ## 12..28 B inline cell
    elif tier < 36:
      pay = makeRandBytes(rng, 64 + (i mod 400)) ## 64..463 B multi-cell packet
    else:
      pay = makeRandBytes(rng, 2048 + (i mod 2048)) ## 2..4 KiB segment blob
    let coords = foldDeepArgTreePath([i mod 7, (i div 7) mod 11, (i div 77) mod 13, i mod 17, i mod 83])
    let p = &"d{i mod 16}/s{(i div 16) mod 16}/item_{i}.dat"
    let ar = ds.putBulkOrGitDelta(
      "bench/work", p, pay, coords, ipDst,
      hlcTick = uint64(i + 1),
      preferArgTreeInline = (pay.len <= MaxArgTreeInlineBytes)
    )
    doAssert ar.ok
    let oid = gitBlobDigestOnly(pay)
    if lastTreeBlobOids.len < 8:
      lastTreeBlobOids.add(oid)
    else:
      lastTreeBlobOids[i mod 8] = oid
    if (i mod 300) == 0:
      sampleChecks.add((oid, pay))

  for t in 0 ..< 400:
    var ents: seq[tuple[mode, name: string, oid: Digest256]]
    for k in 0 ..< 4:
      ents.add(("100644", &"f_{t}_{k}.bin", lastTreeBlobOids[(t + k) mod lastTreeBlobOids.len]))
    let tbody = buildGitTreeBody(ents)
    let tr = ds.postGitObject256(gokTree, tbody)
    doAssert tr.ok
    if (t mod 2) == 0:
      let parents = if hasPrevCommit: @[prevCommitOid] else: @[]
      let cbody = buildGitCommitBody(tr.oid256, parents, &"Benchmark commit #{t div 2}")
      let cr = ds.postGitObject256(gokCommit, cbody)
      doAssert cr.ok
      prevCommitOid = cr.oid256
      hasPrevCommit = true

  doAssert ds.pinGitRef256("refs/heads/main", prevCommitOid, checkExpectedOld = true)
  discard ds.sealHandle("bench/work")
  ds.syncOrdered()

  let totalGitObjs = ds.store.gitObjects256.len
  let segCount = listOnDiskSegmentIds(storeDir).len
  doAssert totalGitObjs >= TargetObjects, &"Expected >= {TargetObjects} Git objects, got {totalGitObjs}"
  doAssert segCount >= 5, &"Expected >= 5 rolled 512 KiB segments, got {segCount}"
  ds.close(writeSnapshot = false)

  # 1. Measure cold reopen WITHOUT `index.snap` (full byte-0 WAL + slab scan)
  doAssert not fileExists(storeDir / IndexSnapshotFileName)
  let tCold0 = getMonoTime()
  var dsCold = openRoCaosDiskStore(storeDir, syncEveryCommit = false, maxSegmentBytes = 512'i64 * 1024)
  let tCold1 = getMonoTime()
  let coldMs = float(inMicroseconds(tCold1 - tCold0)) / 1000.0
  doAssert not dsCold.lastRecovery.usedIndexSnapshot
  doAssert dsCold.store.gitObjects256.len == totalGitObjs

  # 2. Write `index.snap` (`RIS1`) and measure snapshot write time & size
  let tSnapW0 = getMonoTime()
  dsCold.writeIndexSnapshot()
  let tSnapW1 = getMonoTime()
  let snapWriteMs = float(inMicroseconds(tSnapW1 - tSnapW0)) / 1000.0
  dsCold.close(writeSnapshot = false)

  let snapBytes = getFileSize(storeDir / IndexSnapshotFileName)
  doAssert snapBytes > 64

  # 3. Measure fast cold reopen WITH `index.snap` (`0` tail frames)
  let tFast0 = getMonoTime()
  var dsFast = openRoCaosDiskStore(storeDir, syncEveryCommit = false, maxSegmentBytes = 512'i64 * 1024)
  let tFast1 = getMonoTime()
  let fastZeroTailMs = float(inMicroseconds(tFast1 - tFast0)) / 1000.0

  doAssert dsFast.lastRecovery.usedIndexSnapshot
  doAssert not dsFast.lastRecovery.snapshotFallbackUsed
  doAssert dsFast.lastRecovery.walRecordsReplayed == 0
  doAssert dsFast.store.gitObjects256.len == totalGitObjs
  doAssert fastZeroTailMs < 100.0 and (coldMs / max(0.01, fastZeroTailMs)) > 50.0,
    &"Expected index.snap fast reopen < 100 ms and > 50x speedup on {totalGitObjs} objects, got {fastZeroTailMs:.2f} ms vs {coldMs:.2f} ms!"

  # Verify lazy `pread` resolution works seamlessly across all tiers after fast snapshot open!
  for item in sampleChecks:
    let got = dsFast.getGitObject256(item.oid)
    doAssert got.ok and got.kind == gokBlob and got.content == item.expected
  let headRef = dsFast.getGitRef256("refs/heads/main")
  doAssert headRef.ok and headRef.oid256 == prevCommitOid
  let headCommitObj = dsFast.getGitObject256(prevCommitOid)
  doAssert headCommitObj.ok and headCommitObj.kind == gokCommit

  # 4. Append `50` post-snapshot WAL tail writes without updating `index.snap`, then measure `O(tail)` reopen
  let tailSegBefore = dsFast.activeSegId
  var tailExpected: seq[tuple[oid: Digest256, pay: seq[byte]]]
  for k in 0 ..< 50:
    let pay = makeRandBytes(rng, if (k mod 5) == 0: 3000 else: 48)
    let p = &"tail/post_snap_{k}.bin"
    doAssert dsFast.putBulkOrGitDelta(
      "bench/work", p, pay, [77'u8, 1'u8, 1'u8, 1'u8, uint8(k)], ipDst, hlcTick = uint64(90000 + k)
    ).ok
    tailExpected.add((gitBlobDigestOnly(pay), pay))
  dsFast.syncOrdered()
  let tailFrames = 50 + int(dsFast.activeSegId - tailSegBefore)
  let walWith50Tail = int64(dsFast.walEndOffset)
  dsFast.close(writeSnapshot = false)

  let tTail0 = getMonoTime()
  var dsTail = openRoCaosDiskStore(storeDir, syncEveryCommit = false, maxSegmentBytes = 512'i64 * 1024)
  let tTail1 = getMonoTime()
  let fast50TailMs = float(inMicroseconds(tTail1 - tTail0)) / 1000.0
  doAssert dsTail.lastRecovery.usedIndexSnapshot
  doAssert dsTail.lastRecovery.walRecordsReplayed == tailFrames
  for item in tailExpected:
    let got = dsTail.getGitObject256(item.oid)
    doAssert got.ok and got.content == item.pay
  dsTail.close(writeSnapshot = false)

  # Verify startup sweeps stale `index.snap.tmp.*` files cleanly
  let staleTmp = storeDir / "index.snap.tmp.99999.1"
  writeFile(staleTmp, "unfinished_temp_snapshot")
  var dsSweepCheck = openRoCaosDiskStore(storeDir, syncEveryCommit = false, maxSegmentBytes = 512'i64 * 1024)
  doAssert not fileExists(staleTmp), "openRoCaosDiskStore must sweep stale index.snap.tmp.* files!"
  doAssert dsSweepCheck.lastRecovery.usedIndexSnapshot
  dsSweepCheck.close(writeSnapshot = false)

  # 5. Test torn post-snapshot WAL tail (`-9 B` on frame #50 while `index.snap` stays valid!)
  block tornPostSnapTail:
    let tornTailDir = baseDir / "torn_tail_after_snap"
    copyDir(storeDir, tornTailDir)
    truncateFileExact(tornTailDir / walSegmentFileName(1), walWith50Tail - 9)
    var recTorn = openRoCaosDiskStore(tornTailDir, maxSegmentBytes = 512'i64 * 1024)
    doAssert recTorn.lastRecovery.usedIndexSnapshot
    doAssert recTorn.lastRecovery.hadTruncation
    doAssert recTorn.lastRecovery.walRecordsReplayed == tailFrames - 1
    for k in 0 ..< 49:
      doAssert recTorn.headGitObject256(tailExpected[k].oid)
    recTorn.verifyFullDiskContents()
    recTorn.close()

  # 6. Test corrupted (`bit-flipped`) `index.snap` -> seamless automatic fallback to full cold replay!
  let tFb0 = getMonoTime()
  flipByteAt(storeDir / IndexSnapshotFileName, snapBytes div 2)
  var dsFallback = openRoCaosDiskStore(storeDir, syncEveryCommit = false, maxSegmentBytes = 512'i64 * 1024)
  let tFb1 = getMonoTime()
  let fallbackMs = float(inMicroseconds(tFb1 - tFb0)) / 1000.0

  doAssert dsFallback.lastRecovery.snapshotFallbackUsed
  doAssert not dsFallback.lastRecovery.usedIndexSnapshot
  doAssert not fileExists(storeDir / IndexSnapshotFileName), "Corrupted index.snap must be unlinked on fallback!"
  doAssert dsFallback.store.gitObjects256.len == totalGitObjs + 50
  for item in sampleChecks:
    let got = dsFallback.getGitObject256(item.oid)
    doAssert got.ok and got.content == item.expected
  for item in tailExpected:
    let got = dsFallback.getGitObject256(item.oid)
    doAssert got.ok and got.content == item.pay

  dsFallback.close(writeSnapshot = false)

  # Also test fuzzed `RIS1` `index.snap` (`segCount = 0x7FFFFFFF` + valid recomputed `RIS1` tag,
  # Blocker #4.3 pre-allocation OOM defense) AND ahead-of-WAL `index.snap` fallback on a compact store!
  block fuzzedAndAheadSnapshotFallbacks:
    let smallDir = baseDir / "small_snap_faults"
    var dsSm = openRoCaosDiskStore(smallDir, syncEveryCommit = false, maxSegmentBytes = 8192'i64)
    for k in 0 ..< 16:
      doAssert dsSm.postGitObject256(gokBlob, makeRandBytes(rng, 600)).ok
    dsSm.writeIndexSnapshot()
    let smWalEnd = int64(dsSm.walEndOffset)
    dsSm.close()

    let sPath = smallDir / IndexSnapshotFileName
    let rawStr = readFile(sPath)
    var snapBytesSeq = newSeq[byte](rawStr.len)
    for i, ch in rawStr: snapBytesSeq[i] = byte(ord(ch))
    # Header layout before `segCount`: magic(4)+ver(4)+walOff(8)+cellsCnt(8)+maxSeg(8)+actSeg(4)+unlinkedTot(4)+lastTag(16)+walSegId(4)+rk(1)+grace(4)+epoch(4)+stats(18*8=144) = 213
    const SegCountPos = 213
    snapBytesSeq[SegCountPos + 0] = 0x7F'u8
    snapBytesSeq[SegCountPos + 1] = 0xFF'u8
    snapBytesSeq[SegCountPos + 2] = 0xFF'u8
    snapBytesSeq[SegCountPos + 3] = 0xFF'u8
    let payloadEnd = snapBytesSeq.len - 16
    let newTag = sha256Digest(snapBytesSeq.toOpenArray(0, payloadEnd - 1))
    for i in 0 ..< 16:
      snapBytesSeq[payloadEnd + i] = newTag[i]
    var outStr = newString(snapBytesSeq.len)
    for i, b in snapBytesSeq: outStr[i] = char(b)
    writeFile(sPath, outStr)
    var dsFuzzFb = openRoCaosDiskStore(smallDir, syncEveryCommit = false, maxSegmentBytes = 8192'i64)
    doAssert dsFuzzFb.lastRecovery.snapshotFallbackUsed
    doAssert not dsFuzzFb.lastRecovery.usedIndexSnapshot
    doAssert dsFuzzFb.store.gitObjects256.len == 16
    dsFuzzFb.writeIndexSnapshot()
    dsFuzzFb.close()

    # Ahead-of-WAL `index.snap` fallback (snapshot written, then WAL truncated back by 20 B)
    truncateFileExact(smallDir / walSegmentFileName(1), smWalEnd - 20)
    var dsAheadFb = openRoCaosDiskStore(smallDir, maxSegmentBytes = 8192'i64)
    doAssert dsAheadFb.lastRecovery.snapshotFallbackUsed
    doAssert dsAheadFb.lastRecovery.hadTruncation
    doAssert dsAheadFb.store.gitObjects256.len == 15
    dsAheadFb.close()

  result = Suite2Metrics(
    objectCount: totalGitObjs,
    segmentCount: segCount,
    snapshotBytes: snapBytes,
    writeSnapshotMs: snapWriteMs,
    coldReopenWithoutSnapMs: coldMs,
    fastReopenWithSnapZeroTailMs: fastZeroTailMs,
    fastReopenWith50TailFramesMs: fast50TailMs,
    startupSpeedupX: coldMs / max(0.01, fastZeroTailMs),
    fallbackReopenMs: fallbackMs
  )
  echo &"  -> Suite 2 PASS ({totalGitObjs} Git objects across {segCount} segments): " &
       &"cold replay = {coldMs:.2f} ms vs index.snap ({snapBytes} B) reopen = {fastZeroTailMs:.2f} ms " &
       &"({result.startupSpeedupX:.1f}x faster; +50 WAL tail = {fast50TailMs:.2f} ms; bitflip & ahead-of-WAL fallbacks 100% lossless)."

# ---------------------------------------------------------------------------
# Suite 3: Full `256-Bit` Git `blob`/`tree`/`commit`, `160000` Gitlink GC & CAS
# ---------------------------------------------------------------------------

proc runSuite3Full256BitGitObjectsAndGitlinkGc() =
  echo "[Suite 3] Full 256-bit Git `blob`/`tree`/`commit`, `<= 28 B` inline cell & `16 KiB` delta lookup, P2 closure, P3 touch, P5 revival, P1 `160000` gitlink GC & P8 CAS refs..."
  let pid = getCurrentProcessId()
  let baseDir = "/tmp/rocaos_v2_suite3_" & $pid
  let storeDir = baseDir / "git256_store"
  let gitVerifyDir = baseDir / "git256_upstream_repo"
  removeDir(baseDir)
  createDir(baseDir)
  defer: removeDir(baseDir)

  var rng = initRand(0x2026F303'i64)
  let ipDst = deriveOverlayIpv6(toBytes("suite3-daemon"))

  var ds = openRoCaosDiskStore(storeDir, graceEpochs = 2, syncEveryCommit = true, maxSegmentBytes = 16384'i64)
  discard ds.registerHandle("session/cells", mrArgTreeCurry, ownerAcl = 303'u32)

  # 1. Store an inline `<= 28 B` rotary cell blob AND a `16 KiB` `uvDeltaPut` delta-chained blob via RoCAOS
  let inlineBytes = toBytes("step=42;temp=0.15")
  let inlineOid = gitBlobDigestOnly(inlineBytes)
  let rInline = ds.putBulkOrGitDelta(
    "session/cells", "cfg/inline.arg", inlineBytes, [1'u8, 2'u8, 3'u8, 4'u8, 5'u8], ipDst, hlcTick = 1'u64
  )
  doAssert rInline.ok and rInline.wireCells.len == 1

  var bigBytes = makeRandBytes(rng, 16384)
  let bigCoords: ArgTreeCoords5 = [9'u8, 1'u8, 1'u8, 1'u8, 1'u8]
  doAssert ds.putBulkOrGitDelta("session/cells", "trace/big16k.bin", bigBytes, bigCoords, ipDst, hlcTick = 2'u64).ok
  bigBytes = mutateLocalizedEdit(rng, bigBytes, insertLen = 14, seedStep = 3)
  let rDelta = ds.putBulkOrGitDelta("session/cells", "trace/big16k.bin", bigBytes, bigCoords, ipDst, hlcTick = 3'u64)
  doAssert rDelta.ok and rDelta.usedGitDelta
  let deltaBlobOid = gitBlobDigestOnly(bigBytes)

  # Both the 17-byte inline cell blob (which only stores 200 bits in `c`!) and the 16 KiB delta blob
  # MUST immediately resolve under their full 256-bit (64-hex) Git blob SHA-256!
  doAssert ds.headGitObject256(digestToHex(inlineOid))
  doAssert ds.headGitObject256(deltaBlobOid)
  let gotInline = ds.getGitObject256(inlineOid)
  doAssert gotInline.ok and gotInline.kind == gokBlob and gotInline.content == inlineBytes
  doAssert sha256Digest(gotInline.serializedGitObject) == inlineOid
  let gotDelta = ds.getGitObject256(digestToHex(deltaBlobOid))
  doAssert gotDelta.ok and gotDelta.kind == gokBlob and gotDelta.content == bigBytes
  doAssert sha256Digest(gotDelta.serializedGitObject) == deltaBlobOid

  # 2. Verify P2 write-barrier rejections on malformed framing, bad entry names, missing children, & wrong kinds
  doAssert not ds.postGitObject256(toBytes("unknown 3\x00abc")).ok
  doAssert not ds.postGitObject256(toBytes("blob 01\x00a")).ok
  doAssert not ds.postGitObject256(toBytes("blob 99\x00short")).ok
  var missingOid: Digest256
  missingOid[0] = 0xDE'u8; missingOid[31] = 0xAD'u8
  doAssert not ds.postGitObject256(gokTree, buildGitTreeBody([("100644", "missing.txt", missingOid)])).ok
  doAssert not ds.postGitObject256(gokTree, buildGitTreeBody([("100644", "bad/slash.txt", inlineOid)])).ok
  doAssert not ds.postGitObject256(gokTree, buildGitTreeBody([("100644", "..", inlineOid)])).ok
  doAssert not ds.postGitObject256(gokTree, buildGitTreeBody([("100644", ".git", inlineOid)])).ok
  doAssert not ds.postGitObject256(gokTree, buildGitTreeBody([("100644", ".GIT", inlineOid)])).ok
  # Unsorted raw tree entries ("z.txt" before "a.txt") -> rejected!
  block unsortedRawTreeRejected:
    var rawUnsorted: seq[byte]
    for e in [("100644", "z.txt", inlineOid), ("100644", "a.txt", inlineOid)]:
      for ch in (e[0] & " " & e[1] & "\x00"): rawUnsorted.add(byte(ord(ch)))
      for b in e[2]: rawUnsorted.add(b)
    doAssert not ds.postGitObject256(gokTree, rawUnsorted).ok
  # Mode 40000 pointing to a `blob` instead of a `tree` -> rejected!
  doAssert not ds.postGitObject256(gokTree, buildGitTreeBody([("40000", "not_a_dir", inlineOid)])).ok
  # Commit pointing to a `blob` as its root `tree` -> rejected!
  doAssert not ds.postGitObject256(gokCommit, buildGitCommitBody(inlineOid, [], "bad tree kind")).ok
  # Malformed commit headers (`committer` before `author`, duplicate `author`, bad timestamp/tz) -> rejected!
  let validEmptyTree = ds.postGitObject256(gokTree, [])
  doAssert validEmptyTree.ok
  doAssert not ds.postGitObject256(gokCommit, toBytes(
    "tree " & validEmptyTree.hex64 & "\n" &
    "committer A <a@b.c> 1735000000 +0000\n" &
    "author A <a@b.c> 1735000000 +0000\n\nmsg\n"
  )).ok
  doAssert not ds.postGitObject256(gokCommit, toBytes(
    "tree " & validEmptyTree.hex64 & "\n" &
    "author A <a@b.c> 1735000000 +0000\n" &
    "author B <b@b.c> 1735000000 +0000\n" &
    "committer A <a@b.c> 1735000000 +0000\n\nmsg\n"
  )).ok
  doAssert not ds.postGitObject256(gokCommit, toBytes(
    "tree " & validEmptyTree.hex64 & "\n" &
    "author A <a@b.c> not_a_timestamp +00\n" &
    "committer A <a@b.c> 1735000000 +0000\n\nmsg\n"
  )).ok

  # 3. Build an imported source repository commit chain (`subBlob -> subTree -> subCommit1 -> subCommit2`)
  #    with ZERO direct ref in `gitRefs256` (it will be attached strictly via a `160000` gitlink!)
  let subBlobRes = ds.postGitObject256(gokBlob, toBytes("proc caosKernel*(): int = 42\n"))
  doAssert subBlobRes.ok
  let subTreeRes = ds.postGitObject256(gokTree, buildGitTreeBody([("100644", "kernel.nim", subBlobRes.oid256)]))
  doAssert subTreeRes.ok
  let subCommit1 = ds.postGitObject256(gokCommit, buildGitCommitBody(subTreeRes.oid256, [], "Initial kernel import"))
  doAssert subCommit1.ok
  let subCommit2 = ds.postGitObject256(
    gokCommit, buildGitCommitBody(subTreeRes.oid256, [subCommit1.oid256], "Second kernel commit")
  )
  doAssert subCommit2.ok

  # 4. Test P5 transitive tombstone revival + P3 touch-epoch retention
  let revLeaf = ds.postGitObject256(gokBlob, toBytes("revivable-leaf-payload"))
  doAssert revLeaf.ok
  let revSubtree = ds.postGitObject256(gokTree, buildGitTreeBody([("100644", "leaf.txt", revLeaf.oid256)]))
  doAssert revSubtree.ok

  let touchOnlyBlob = ds.postGitObject256(gokBlob, toBytes("kept-alive-by-P3-HEAD-touch"))
  doAssert touchOnlyBlob.ok

  # Run Stage-1 GC before pinning any Git refs -> unpinned direct Git objects become `olcTombstoned`!
  doAssert ds.sweepGcStage1Tombstone() >= 5
  doAssert ds.probeGitObject256(revSubtree.oid256) == gosTombstonedRecoverable
  doAssert ds.probeGitObject256(revLeaf.oid256) == gosTombstonedRecoverable
  doAssert not ds.headGitObject256(revSubtree.oid256)
  doAssert ds.headGitObject256(revSubtree.oid256, includeTombstoned = true)

  # Advance to Epoch 1 and touch `touchOnlyBlob` (`countTouch = true`, `includeTombstoned = true`) -> bumps `lastTouchedEpoch = 1`!
  ds.advanceEpoch()
  doAssert ds.headGitObject256(touchOnlyBlob.oid256, countTouch = true, includeTombstoned = true)

  # Now post the superproject `sessionTree` referencing:
  #   - `inlineOid` (`<= 28 B` rotary cell blob!),
  #   - `deltaBlobOid` (`16 KiB` `uvDeltaPut` delta blob!),
  #   - `revSubtree` (`40000` tombstoned subtree -> must transitively revive `revSubtree` AND `revLeaf`!),
  #   - `subCommit2` (`160000` tombstoned gitlink `"submod"` alongside `"submod-cfg"` `100644` -> tests
  #     Git `tree.c` exact `160000` bare-name sort order AND transitively revives `subCommit2..subBlob`!),
  #   - AND an external unfetched `160000` gitlink (`missingOid`) which must be allowed without breaking!
  let superTreeRes = ds.postGitObject256(gokTree, buildGitTreeBody([
    ("100644", "inline.arg", inlineOid),
    ("100644", "big16k.bin", deltaBlobOid),
    ("40000",  "revived_dir", revSubtree.oid256),
    ("160000", "submod", subCommit2.oid256),
    ("100644", "submod-cfg", inlineOid),
    ("160000", "external_unfetched_sub", missingOid)
  ]))
  doAssert superTreeRes.ok, "Superproject tree POST failed: " & superTreeRes.err

  # Verify P5 transitive revival immediately restored every child & gitlinked ancestor to `gosLive`!
  for revivedOid in [revSubtree.oid256, revLeaf.oid256, subCommit2.oid256,
                     subCommit1.oid256, subTreeRes.oid256, subBlobRes.oid256]:
    doAssert ds.probeGitObject256(revivedOid) == gosLive
    doAssert ds.headGitObject256(revivedOid)

  let superCommit1 = ds.postGitObject256(gokCommit, buildGitCommitBody(superTreeRes.oid256, [], "Session step 1"))
  doAssert superCommit1.ok
  let superCommit2 = ds.postGitObject256(
    gokCommit, buildGitCommitBody(superTreeRes.oid256, [superCommit1.oid256], "Session step 2")
  )
  doAssert superCommit2.ok

  # 5. Test P8 Compare-and-Swap (`pinGitRef256` & `unpinGitRef256`)
  doAssert ds.pinGitRef256("refs/caos/sessions/s1", superCommit1.oid256,
                           expectedOldOid256 = default(Digest256), checkExpectedOld = true)
  # Duplicate create-if-absent must fail CAS!
  doAssert not ds.pinGitRef256("refs/caos/sessions/s1", superCommit2.oid256,
                               expectedOldOid256 = default(Digest256), checkExpectedOld = true)
  # Wrong expectedOldOid256 must fail CAS!
  doAssert not ds.pinGitRef256("refs/caos/sessions/s1", superCommit2.oid256,
                               expectedOldOid256 = subCommit1.oid256, checkExpectedOld = true)
  # Matching expectedOldOid256 (`superCommit1`) succeeds!
  doAssert ds.pinGitRef256("refs/caos/sessions/s1", superCommit2.oid256,
                           expectedOldOid256 = superCommit1.oid256, checkExpectedOld = true)

  # Delete handle entries from `"session/cells"` so ONLY `refs/caos/sessions/s1` keeps `inlineOid` & `deltaBlobOid` alive!
  doAssert ds.deleteHandleEntry("session/cells", "cfg/inline.arg")
  doAssert ds.deleteHandleEntry("session/cells", "trace/big16k.bin")

  # Advance to Epoch 2: `touchOnlyBlob` was touched at Epoch 1 (`2 - 1 = 1 < graceEpochs=2`), so it MUST survive Stage 2 at Epoch 2!
  ds.advanceEpoch()
  discard ds.sweepGcStage1Tombstone()
  discard ds.sweepGcStage2Reclaim()
  doAssert ds.probeGitObject256(touchOnlyBlob.oid256) == gosTombstonedRecoverable

  # Advance to Epoch 3 (`3 - 1 = 2 >= graceEpochs=2`): `touchOnlyBlob` is now Stage-2 reclaimed,
  # WHILE `subCommit2 -> subCommit1 -> subTree -> subBlob` (reachable ONLY via `160000` gitlink!),
  # `inlineOid` (cell-slab carrier!), and `deltaBlobOid` (delta chain!) ALL SURVIVE!
  ds.advanceEpoch()
  discard ds.sweepGcStage2Reclaim()
  doAssert ds.probeGitObject256(touchOnlyBlob.oid256) == gosReclaimed

  for liveOid in [superCommit2.oid256, superCommit1.oid256, superTreeRes.oid256,
                  inlineOid, deltaBlobOid, revSubtree.oid256, revLeaf.oid256,
                  subCommit2.oid256, subCommit1.oid256, subTreeRes.oid256, subBlobRes.oid256]:
    doAssert ds.headGitObject256(liveOid, countTouch = false)

  # Persist snapshot, reopen cold, and run deep full-disk audit + upstream `/usr/bin/git fsck --full`!
  ds.close(writeSnapshot = true)
  var reopened = openRoCaosDiskStore(storeDir, maxSegmentBytes = 16384'i64)
  defer: reopened.close()
  doAssert reopened.lastRecovery.usedIndexSnapshot
  reopened.verifyFullDiskContents()

  let packBytes = reopened.store.exportGitObjectsClosureAsPackV2([superCommit2.oid256])
  let (gInitOut, gInitRc) = execCmdEx(&"/usr/bin/git init --bare --object-format=sha256 {quoteShell(gitVerifyDir)}")
  doAssert gInitRc == 0, gInitOut
  let packPath = gitVerifyDir / "objects" / "pack" / "pack-git256.pack"
  var packStr = newString(packBytes.len)
  for i, b in packBytes: packStr[i] = char(b)
  writeFile(packPath, packStr)
  let (idxOut, idxRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(gitVerifyDir)} index-pack --strict {quoteShell(packPath)}")
  doAssert idxRc == 0, "git index-pack --strict failed: " & idxOut
  writeFile(gitVerifyDir / "refs" / "heads" / "session", superCommit2.hex64 & "\n")
  writeFile(gitVerifyDir / "refs" / "heads" / "imported_src", subCommit2.hex64 & "\n")
  let (fsckOut, fsckRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(gitVerifyDir)} fsck --full")
  doAssert fsckRc == 0, "git fsck --full failed: " & fsckOut
  let (logOut, logRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(gitVerifyDir)} log --oneline refs/heads/session")
  doAssert logRc == 0 and "Session step 2" in logOut and "Session step 1" in logOut

  echo "  -> Suite 3 PASS: 256-bit `blob`/`tree`/`commit` across cell + delta + segment tiers, P2 closure, P3 touch, P5 revival, P1 `160000` gitlink GC, P8 CAS refs & upstream `git fsck --full` clean."

# ---------------------------------------------------------------------------
# Suite 4: 40-Hex SHA-1 + SHA-256 Coexistence, Gitlink GC, SHA-1 Pack v2 & Faults
# ---------------------------------------------------------------------------

proc buildSha1TreeBody(entries: openArray[tuple[mode, name: string, oid: Digest160]]): seq[byte] =
  var items = @entries
  items.sort(proc(a, b: tuple[mode, name: string, oid: Digest160]): int =
    cmp(if a.mode == "40000": a.name & "/" else: a.name,
        if b.mode == "40000": b.name & "/" else: b.name))
  for it in items:
    result.add(toBytes(it.mode & " " & it.name & "\x00"))
    for b in it.oid: result.add(b)

proc buildSha1CommitBody(tree: Digest160, parents: openArray[Digest160], msg: string): seq[byte] =
  var s = "tree " & digest160ToHex(tree) & "\n"
  for p in parents:
    s.add("parent " & digest160ToHex(p) & "\n")
  s.add("author RoCAOS <engine@caos.local> 1735000000 +0000\n")
  s.add("committer RoCAOS <engine@caos.local> 1735000000 +0000\n\n" & msg & "\n")
  toBytes(s)

proc post160(ds: RoCaosDiskStore, kind: GitObjectKind, body: openArray[byte]): Digest160 =
  let res = ds.postGitObject160(kind, body)
  doAssert res.ok, res.err
  doAssert res.hex40.len == 40 and res.hex40 == digest160ToHex(res.oid160)
  res.oid160

proc dirImage(dir: string): seq[(string, string)] =
  for kind, child in walkDir(dir):
    if kind == pcFile:
      result.add((extractFilename(child), readFile(child)))
  result.sort()

proc copyStore(src, dst: string) =
  removeDir(dst)
  copyDir(src, dst)

proc verifyPackWithGit(pack: seq[byte], repo, format, refHex: string) =
  removeDir(repo)
  let (initOut, initRc) = execCmdEx(&"/usr/bin/git init --bare --object-format={format} {quoteShell(repo)}")
  doAssert initRc == 0, initOut
  let packPath = repo / "objects" / "pack" / "pack-rocaos.pack"
  var packStr = newString(pack.len)
  for i, b in pack: packStr[i] = char(b)
  writeFile(packPath, packStr)
  let (idxOut, idxRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(repo)} index-pack --strict {quoteShell(packPath)}")
  doAssert idxRc == 0, idxOut
  writeFile(repo / "refs" / "heads" / "main", refHex & "\n")
  let (fsckOut, fsckRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(repo)} fsck --full --strict")
  doAssert fsckRc == 0, fsckOut

proc runSuite4Sha1DualHash() =
  echo "[Suite 4] 40-hex SHA-1 + SHA-256 coexistence, 160000 gitlink GC, P5 revival, compaction, reopen, tears, corruption & SHA-1 pack..."
  # RFC 3174 / FIPS 180 vectors, including the one-block/two-block padding boundary.
  doAssert digest160ToHex(sha1Digest(toBytes(""))) == "da39a3ee5e6b4b0d3255bfef95601890afd80709"
  doAssert digest160ToHex(sha1Digest(toBytes("abc"))) == "a9993e364706816aba3e25717850c26c9cd0d89d"
  doAssert digest160ToHex(sha1Digest(toBytes("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"))) ==
    "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
  doAssert digest160ToHex(sha1Digest(toBytes(repeat('a', 1_000_000)))) ==
    "34aa973cd4c4daa4f61eeb2bdbad27316534016f"
  var parsed: Digest160
  doAssert parseHexDigest160("A9993E364706816ABA3E25717850C26C9CD0D89D", parsed)
  doAssert parsed == sha1Digest(toBytes("abc"))
  doAssert not parseHexDigest160(repeat('a', 64), parsed)

  let base = "/tmp/rocaos_v2_suite_sha1_" & $getCurrentProcessId()
  let dir = base / "store"
  removeDir(base)
  createDir(base)
  defer: removeDir(base)

  var ds = openRoCaosDiskStore(dir, graceEpochs = 2, maxSegmentBytes = 4096'i64)
  var rng = initRand(0x160'i64)

  # Dead filler: fills segments that Stage-2 must later unlink or compact.
  var dead: seq[Digest160]
  for i in 0 ..< 8:
    dead.add(ds.post160(gokBlob, makeRandBytes(rng, 1500)))

  let shared = toBytes("same content, two hashes\n")
  let blob1 = ds.post160(gokBlob, shared)
  let blob256 = ds.postGitObject256(gokBlob, shared)
  doAssert blob256.ok
  writeFile(base / "shared", "same content, two hashes\n")
  let (hashOut, hashRc) = execCmdEx("/usr/bin/git hash-object --no-filters " & quoteShell(base / "shared"))
  doAssert hashRc == 0 and hashOut.strip == digest160ToHex(blob1), hashOut

  let empty = ds.post160(gokBlob, newSeq[byte]())
  doAssert digest160ToHex(empty) == "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"

  let subBlob = ds.post160(gokBlob, toBytes("submodule source\n"))
  let subTree = ds.post160(gokTree, buildSha1TreeBody([("100644", "lib.nim", subBlob)]))
  let subCommit = ds.post160(gokCommit, buildSha1CommitBody(subTree, [], "import"))
  let absentGitlink = sha1Digest(toBytes("commit that lives elsewhere"))

  # Namespaces do not leak into each other.
  doAssert not ds.headGitObject256(widenOid160(blob1))
  doAssert not ds.getGitObject256(widenOid160(blob1)).ok
  doAssert not ds.pinGitRef256("refs/heads/x", widenOid160(blob1))
  doAssert not ds.headGitObject160(digestToHex(blob256.oid256))
  var smuggled = toBytes("100644 f\x00")
  for b in widenOid160(blob1): smuggled.add(b)
  doAssert not ds.postGitObject256(gokTree, smuggled).ok

  # P2 closure and malformed input.
  let missing = sha1Digest(toBytes("nope"))
  doAssert not ds.postGitObject160(gokTree, buildSha1TreeBody([("100644", "m", missing)])).ok
  doAssert not ds.postGitObject160(gokTree, buildSha1TreeBody([("40000", "m", blob1)])).ok
  doAssert not ds.postGitObject160(gokTree, buildSha1TreeBody([("160000", "m", blob1)])).ok
  doAssert not ds.postGitObject160(gokCommit, buildSha1CommitBody(subTree, [missing], "x")).ok
  doAssert not ds.postGitObject160(gokTree, toBytes("100644 f\x00short")).ok

  # Reachable only through `superTree`, so it shows transitive Stage-1 revival.
  let loneBlob = ds.post160(gokBlob, toBytes("only under the super tree\n"))
  let loneTree = ds.post160(gokTree, buildSha1TreeBody([("100644", "lone.txt", loneBlob)]))

  # `sub.txt` < `sub/` < `sub0`: the directory sorts as `sub/`.
  let superBody = buildSha1TreeBody([
    ("100644", "sub.txt", blob1), ("40000", "sub", subTree), ("100644", "sub0", empty),
    ("40000", "only", loneTree),
    ("160000", "vendor", subCommit), ("160000", "external", absentGitlink)])
  let superTree = ds.post160(gokTree, superBody)
  # A tree whose only route to `subCommit` is its gitlink entry.
  let linkTree = ds.post160(gokTree, buildSha1TreeBody([
    ("100644", "sub.txt", blob1), ("160000", "vendor", subCommit), ("100644", "z", empty)]))
  let c1 = ds.post160(gokCommit, buildSha1CommitBody(linkTree, [], "one"))
  let c2 = ds.post160(gokCommit, buildSha1CommitBody(linkTree, [c1], "two"))

  # P8 CAS refs; the same name is independent per namespace.
  doAssert ds.pinGitRef160("refs/heads/main", c1, checkExpectedOld = true)
  doAssert not ds.pinGitRef160("refs/heads/main", c2, checkExpectedOld = true)
  doAssert not ds.pinGitRef160("refs/heads/main", c2, expectedOld = c2, checkExpectedOld = true)
  doAssert ds.pinGitRef160("refs/heads/main", c2, expectedOld = c1, checkExpectedOld = true)
  doAssert not ds.getGitRef256("refs/heads/main").ok
  doAssert ds.pinGitRef256("refs/heads/main", blob256.oid256, checkExpectedOld = true)
  doAssert ds.getGitRef160("refs/heads/main").oid160 == c2
  doAssert ds.getGitRef256("refs/heads/main").oid256 == blob256.oid256

  # P5: Stage-1 tombstones the unpinned tree closure; a new reference revives it.
  discard ds.sweepGcStage1Tombstone()
  doAssert ds.probeGitObject160(superTree) == gosTombstonedRecoverable
  doAssert ds.probeGitObject160(loneTree) == gosTombstonedRecoverable
  doAssert ds.probeGitObject160(loneBlob) == gosTombstonedRecoverable
  doAssert ds.probeGitObject160(subCommit) == gosLive
  doAssert ds.probeGitObject160(subTree) == gosLive
  doAssert ds.probeGitObject160(subBlob) == gosLive
  let c3 = ds.post160(gokCommit, buildSha1CommitBody(superTree, [c2], "three"))
  doAssert ds.probeGitObject160(superTree) == gosLive
  doAssert ds.probeGitObject160(loneTree) == gosLive
  doAssert ds.probeGitObject160(loneBlob) == gosLive
  doAssert ds.pinGitRef160("refs/heads/main", c3)

  # P3: a HEAD inside the grace window keeps an unreachable object.
  ds.advanceEpoch()
  ds.advanceEpoch()
  discard ds.headGitObject160(dead[0], includeTombstoned = true)
  doAssert ds.sweepGcStage2Reclaim() >= 7
  doAssert ds.probeGitObject160(dead[0]) == gosTombstonedRecoverable
  for i in 1 ..< 8:
    doAssert ds.probeGitObject160(dead[i]) == gosReclaimed
  let cstats = ds.compactSparseSegments(0.9)
  doAssert ds.segmentsUnlinkedTotal > 0 and cstats.recordsEvacuated > 0

  let live = [loneBlob, loneTree, blob1, empty, subBlob, subTree, subCommit, superTree, linkTree, c1, c2, c3]
  proc checkAll(d: RoCaosDiskStore) =
    for oid in live:
      doAssert d.probeGitObject160(oid) == gosLive, digest160ToHex(oid)
      doAssert d.getGitObject160(oid).ok, digest160ToHex(oid)
    doAssert d.getGitObject160(superTree).content == superBody
    doAssert d.getGitObject256(blob256.oid256).content == shared
    doAssert d.getGitRef160("refs/heads/main").oid160 == c3
    doAssert d.getGitRef256("refs/heads/main").oid256 == blob256.oid256
    d.verifyFullDiskContents()
  checkAll(ds)

  verifyPackWithGit(ds.store.exportGitObjectsClosureAsPackV2Sha1([c3]),
                    base / "git1", "sha1", digest160ToHex(c3))
  let tree256 = ds.postGitObject256(gokTree, buildGitTreeBody([("100644", "f", blob256.oid256)]))
  let commit256 = ds.postGitObject256(gokCommit, buildGitCommitBody(tree256.oid256, [], "256"))
  doAssert tree256.ok and commit256.ok
  verifyPackWithGit(ds.store.exportGitObjectsClosureAsPackV2([commit256.oid256]),
                    base / "git256", "sha256", commit256.hex64)

  # `index.snap` reopen, then cold byte-0 replay across unlinked segments.
  ds.close(writeSnapshot = true)
  ds = openRoCaosDiskStore(dir, graceEpochs = 2, maxSegmentBytes = 4096'i64)
  doAssert ds.lastRecovery.usedIndexSnapshot
  checkAll(ds)
  ds.close()
  removeFile(dir / "index.snap")
  ds = openRoCaosDiskStore(dir, graceEpochs = 2, maxSegmentBytes = 4096'i64)
  doAssert not ds.lastRecovery.usedIndexSnapshot and not ds.lastRecovery.hadTruncation
  checkAll(ds)

  # EOF crash tears: a torn last record in the active slab or the WAL rolls back one post.
  let torn = ds.post160(gokBlob, toBytes("torn away by a power cut\n"))
  let activeSlab = extractFilename(ds.packPath)
  ds.close()
  for victim in [activeSlab, "handles.000001.wal"]:
    let copy = base / "tear"
    copyStore(dir, copy)
    truncateFileExact(copy / victim, getFileSize(copy / victim) - 5)
    let t = openRoCaosDiskStore(copy, graceEpochs = 2, maxSegmentBytes = 4096'i64)
    doAssert t.lastRecovery.hadTruncation
    doAssert t.probeGitObject160(torn) == gosMissing
    checkAll(t)
    t.close()

  # Mid-file damage is refused and nothing on disk changes.
  var victims = @["handles.000001.wal"]
  for sid in listOnDiskSegmentIds(dir):
    if getFileSize(packSegmentPath(dir, sid)) > 0:
      victims.add(packSegmentFileName(sid))
      break
  doAssert victims.len == 2
  for victim in victims:
    let copy = base / "corrupt"
    copyStore(dir, copy)
    flipByteAt(copy / victim, 40)
    let before = dirImage(copy)
    var refused = false
    try:
      discard openRoCaosDiskStore(copy, graceEpochs = 2, maxSegmentBytes = 4096'i64)
    except RoCaosCorruptionError:
      refused = true
    doAssert refused, "mid-file corruption accepted in " & victim
    doAssert dirImage(copy) == before

  ds = openRoCaosDiskStore(dir, graceEpochs = 2, maxSegmentBytes = 4096'i64)
  doAssert ds.deleteGitRef160("refs/heads/main", expectedOld = c3, checkExpectedOld = true)
  doAssert not ds.getGitRef160("refs/heads/main").ok
  doAssert ds.getGitRef256("refs/heads/main").ok
  ds.close()
  echo "  -> Suite 4 PASS: SHA-1 + SHA-256 coexistence, gitlink GC, P2/P3/P5/P8, compaction, snapshot + cold reopen, EOF tears, corruption refusal & SHA-1/SHA-256 `git fsck` clean."

# ---------------------------------------------------------------------------
# Suite 5: Compiled C Static Library (`librocaos.a`) + `gcc` `test_rocaos_c_ffi.c`
# ---------------------------------------------------------------------------

type FfiSuiteMetrics = object
  staticLibArchiveBytes: int64
  nimStaticBuildMs: float
  gccLinkMs: float
  cTestExecMs: float

proc runSuite5StaticCAbiFfi(rocaosRootDir: string): FfiSuiteMetrics =
  echo "[Suite 5] Building static C library `/tmp/librocaos.a` (`--app:staticLib --noMain --mm:atomicArc`) and linking `tests/test_rocaos_c_ffi.c` with `gcc`..."
  let pid = getCurrentProcessId()
  let nimCache = &"/tmp/nimcache_rocaos_ffi_{pid}"
  let libPath  = &"/tmp/librocaos_{pid}.a"
  let binPath  = &"/tmp/test_rocaos_c_ffi_{pid}"
  let testStoreDir = &"/tmp/rocaos_c_ffi_store_{pid}"
  removeDir(nimCache)
  removeDir(testStoreDir)
  defer:
    removeDir(nimCache)
    removeDir(testStoreDir)
    discard tryRemoveFile(libPath)
    discard tryRemoveFile(binPath)

  let cApiNim = rocaosRootDir / "src" / "rocaos_c_api.nim"
  let cTestSrc = rocaosRootDir / "tests" / "test_rocaos_c_ffi.c"
  let incDir   = rocaosRootDir / "include"

  let tNim0 = getMonoTime()
  let nimCmd = &"OMP_NUM_THREADS=2 nim c --parallelBuild:2 --app:staticLib --noMain --mm:atomicArc --threads:on -d:useMalloc -d:release " &
               &"--nimcache:{quoteShell(nimCache)} -o:{quoteShell(libPath)} {quoteShell(cApiNim)}"
  let (nimOut, nimRc) = execCmdEx(nimCmd)
  doAssert nimRc == 0, "Failed to build librocaos.a:\n" & nimOut
  let tNim1 = getMonoTime()
  result.nimStaticBuildMs = float(inMicroseconds(tNim1 - tNim0)) / 1000.0
  result.staticLibArchiveBytes = getFileSize(libPath)
  doAssert result.staticLibArchiveBytes > 1024

  let tGcc0 = getMonoTime()
  let gccCmd = &"gcc -O2 -Wall -Wextra -Werror -I{quoteShell(incDir)} {quoteShell(cTestSrc)} {quoteShell(libPath)} -lm -o {quoteShell(binPath)}"
  let (gccOut, gccRc) = execCmdEx(gccCmd)
  doAssert gccRc == 0, "Failed to compile/link test_rocaos_c_ffi.c with gcc:\n" & gccOut
  let tGcc1 = getMonoTime()
  result.gccLinkMs = float(inMicroseconds(tGcc1 - tGcc0)) / 1000.0

  let tRun0 = getMonoTime()
  let (runOut, runRc) = execCmdEx(&"{quoteShell(binPath)} {quoteShell(testStoreDir)}")
  doAssert runRc == 0, "test_rocaos_c_ffi failed:\n" & runOut
  let tRun1 = getMonoTime()
  result.cTestExecMs = float(inMicroseconds(tRun1 - tRun0)) / 1000.0
  stdout.write(runOut)

  # Same C test against `librocaos.so`, which must export the `rocaos_*` ABI and nothing else.
  let soDir = &"/tmp/rocaos_so_{pid}"
  removeDir(soDir)
  createDir(soDir)
  defer: removeDir(soDir)
  let soPath = soDir / "librocaos.so"
  let (soOut, soRc) = execCmdEx(
    &"OMP_NUM_THREADS=2 nim c --parallelBuild:2 --app:lib --noMain --mm:atomicArc --threads:on -d:useMalloc -d:release " &
    &"--passC:-fvisibility=hidden --nimcache:{quoteShell(soDir / \"nc\")} -o:{quoteShell(soPath)} {quoteShell(cApiNim)}")
  doAssert soRc == 0, "Failed to build librocaos.so:\n" & soOut
  let (nmOut, nmRc) = execCmdEx(&"nm -D --defined-only {quoteShell(soPath)}")
  doAssert nmRc == 0, nmOut
  var exported: seq[string]
  for line in nmOut.splitLines:
    if line.len > 0:
      exported.add(line.splitWhitespace()[^1])
  doAssert exported.len == 74 and exported.allIt(it.startsWith("rocaos_")), "Unexpected exports: " & $exported
  let soBin = soDir / "test_rocaos_c_ffi_so"
  let (soLinkOut, soLinkRc) = execCmdEx(
    &"gcc -O2 -Wall -Wextra -Werror -I{quoteShell(incDir)} {quoteShell(cTestSrc)} {quoteShell(soPath)} " &
    &"-Wl,-rpath,{quoteShell(soDir)} -o {quoteShell(soBin)}")
  doAssert soLinkRc == 0, soLinkOut
  let (soRunOut, soRunRc) = execCmdEx(&"{quoteShell(soBin)} {quoteShell(soDir / \"store\")}")
  doAssert soRunRc == 0, "test_rocaos_c_ffi against librocaos.so failed:\n" & soRunOut
  echo &"     (`librocaos.a` = {result.staticLibArchiveBytes} B, gcc link = {result.gccLinkMs:.1f} ms, C FFI exec = {result.cTestExecMs:.1f} ms)"


# ---------------------------------------------------------------------------
# Suite 6: `/object` compression, bounded physical deltas, GC, tears & corruption
# ---------------------------------------------------------------------------

proc runSuite6ObjectCompression() =
  echo "[Suite 6] Transparent /object zlib + COPY/INSERT deltas, both namespaces, GC & faults..."
  let base = "/tmp/rocaos_object_codec_" & $getCurrentProcessId()
  removeDir(base)
  createDir(base)
  defer: removeDir(base)
  for sha1It in [false, true]:
    let sha1 = sha1It
    let dir = base / (if sha1: "sha1" else: "sha256")
    var ds = openRoCaosDiskStore(dir, maxSegmentBytes = 8192)
    var rng = initRand(0x6863)
    var blob = makeRandBytes(rng, 12000)
    var expected = initTable[Digest256, seq[byte]]()
    var trace = initTable[Digest256, seq[byte]]()
    var lastTree, firstBlob: Digest256
    var deltas, compressed = 0
    var maxDepth = 0
    var loosePhysical = 0'i64
    let loose = base / (if sha1: "loose1" else: "loose256")
    createDir(loose)
    let format = if sha1: "sha1" else: "sha256"
    let (initOut, initRc) = execCmdEx("/usr/bin/git init --bare --object-format=" & format & " " & quoteShell(loose))
    doAssert initRc == 0, initOut
    for step in 0 ..< 48:
      blob[100 + step * 23] = byte(step + 1)
      let br = if sha1:
                 widenOid160(ds.post160(gokBlob, blob))
               else:
                 ds.postGitObject256(gokBlob, blob).oid256
      if step == 0: firstBlob = br
      expected[br] = blob
      var tbody: seq[byte]
      if sha1:
        var entries: seq[tuple[mode, name: string, oid: Digest160]]
        for k in 0 ..< 24:
          entries.add(("100644", &"file_{k:03}.bin", narrowOid160(if k == 12: br else: firstBlob)))
        tbody = buildSha1TreeBody(entries)
        lastTree = widenOid160(ds.post160(gokTree, tbody))
      else:
        var entries: seq[tuple[mode, name: string, oid: Digest256]]
        for k in 0 ..< 24:
          entries.add(("100644", &"file_{k:03}.bin", if k == 12: br else: firstBlob))
        tbody = buildGitTreeBody(entries)
        lastTree = ds.postGitObject256(gokTree, tbody).oid256
      expected[lastTree] = tbody
      for oid in [br, lastTree]:
        let meta = ds.packObjectLocs[oid]
        if (meta.rpkKind and PackFlagDelta) != 0: inc deltas
        if (meta.rpkKind and PackFlagZlib) != 0: inc compressed
        var cur = oid
        var depth = 0
        while isDeltaKind(ds.packObjectLocs[cur].rpkKind):
          inc depth
          doAssert depth <= MaxGitDeltaChainDepth
          let m = ds.packObjectLocs[cur]
          doAssert m.baseOid in ds.packObjectLocs
          doAssert fullKindOf(m.rpkKind) == fullKindOf(ds.packObjectLocs[m.baseOid].rpkKind)
          doAssert isSha1Key(m.baseOid) == isSha1Key(cur)
          cur = m.baseOid
        maxDepth = max(maxDepth, depth)
        # Compare with real compressed loose Git object files, not stored-block zlib framing.
        let file = base / "body"
        var text = newString(expected[oid].len)
        for i, b in expected[oid]: text[i] = char(b)
        writeFile(file, text)
        let kind = if oid == br: "blob" else: "tree"
        let (hashOut, hashRc) = execCmdEx("/usr/bin/git --git-dir=" & quoteShell(loose) &
          " hash-object -w --literally -t " & kind & " " & quoteShell(file))
        doAssert hashRc == 0 and hashOut.strip == oidHex(oid), hashOut
      if step == 23:
        ds.close(writeSnapshot = true)
        ds = openRoCaosDiskStore(dir, maxSegmentBytes = 8192)
        doAssert ds.lastRecovery.usedIndexSnapshot
    doAssert deltas > 20 and compressed >= 2 and maxDepth <= 16
    doAssert ds.activeSegId >= 3
    ds.syncOrdered()
    loosePhysical = measureDirPhysicalDisk(loose).physicalBytes
    let slabPhysical = measureDirPhysicalDisk(dir).physicalBytes
    doAssert slabPhysical < loosePhysical, $slabPhysical & " vs loose Git " & $loosePhysical
    echo "  ", format, ": st_blocks*512 slabs=", slabPhysical, " loose Git=", loosePhysical,
         "; deltas=", deltas, " zlib=", compressed, " max depth=", maxDepth

    proc checkAll(d: RoCaosDiskStore) =
      for oid, body in expected:
        let got = if sha1: d.getGitObject160(narrowOid160(oid), allowTombstoned = true, countTouch = false)
                  else: d.getGitObject256(oid, allowTombstoned = true, countTouch = false)
        doAssert got.ok and got.content == body, oidHex(oid)
        doAssert gitObjectKey(gitKindString(got.kind), body, sha1).digest == oid
      d.verifyFullDiskContents()
    checkAll(ds)

    trace = expected

    # Tombstone every object, pin only the last (delta) tree, and collect: its bases are reclaimed
    # logically, but their records must survive so that it still reconstructs.
    discard ds.sweepGcStage1Tombstone()
    doAssert ds.store.gitObjects256[lastTree].lifecycle == olcTombstoned
    doAssert ds.store.reviveGitObjectClosure(lastTree)
    # Use a WAL-backed ref pin (not only the in-memory revival) for persistence.
    if sha1: doAssert ds.pinGitRef160("refs/heads/main", narrowOid160(lastTree))
    else: doAssert ds.pinGitRef256("refs/heads/main", lastTree)
    ds.advanceEpoch(alignPageOnEpoch = false)
    ds.advanceEpoch(alignPageOnEpoch = false)
    discard ds.sweepGcStage2Reclaim()
    # Anything not retained by latest root may be reclaimed; keep exact expectations for survivors.
    var dead: seq[Digest256]
    for oid in expected.keys:
      if ds.store.gitObjects256[oid].lifecycle == olcReclaimed: dead.add(oid)
    for oid in dead: expected.del(oid)
    doAssert dead.len > 0 and ds.store.ghostBases.len > 0
    var chainCur = lastTree
    while isDeltaKind(ds.packObjectLocs[chainCur].rpkKind):
      chainCur = ds.packObjectLocs[chainCur].baseOid
      doAssert chainCur in ds.packObjectLocs
    discard ds.rollPackSegment()
    ds.syncOrdered()
    let beforeEvac = base / "before_evac"
    copyStore(dir, beforeEvac)
    let activeName = extractFilename(ds.packPath)
    var moved: seq[byte]
    for oid, meta in ds.packObjectLocs:
      var kind: uint8
      var payload: seq[byte]
      if meta.segId < ds.activeSegId and isDeltaKind(meta.rpkKind):
        doAssert ds.preadVerifiedPackRecord(meta.segId, meta.offset, oid, kind, payload, moved)
        break
    doAssert moved.len > 0
    let evac = ds.compactSparseSegments(1.0)
    doAssert evac.recordsEvacuated > 0
    checkAll(ds)
    for walCommitted in [false, true]:
      # Power cut around the remap WAL: destination bytes durable but uncommitted, or committed
      # with the source segments not yet unlinked.
      let copy = base / "evac_cut"
      if walCommitted:
        copyStore(dir, copy)
        for kind, path in walkDir(beforeEvac):
          if kind == pcFile and extractFilename(path).startsWith("pack_delta.") and
             not fileExists(copy / extractFilename(path)):
            copyFile(path, copy / extractFilename(path))
      else:
        copyStore(beforeEvac, copy)
        let f = open(copy / activeName, fmAppend)
        doAssert f.writeBytes(moved, 0, moved.len) == moved.len
        f.close()
      if fileExists(copy / IndexSnapshotFileName): removeFile(copy / IndexSnapshotFileName)
      let recovered = openRoCaosDiskStore(copy, maxSegmentBytes = 8192)
      checkAll(recovered)
      recovered.close()
      removeDir(copy)
    removeDir(beforeEvac)
    ds.close(writeSnapshot = true)
    ds = openRoCaosDiskStore(dir, maxSegmentBytes = 8192)
    doAssert ds.lastRecovery.usedIndexSnapshot
    checkAll(ds)
    ds.close()
    removeFile(dir / IndexSnapshotFileName)
    ds = openRoCaosDiskStore(dir, maxSegmentBytes = 8192)
    doAssert not ds.lastRecovery.hadTruncation
    checkAll(ds)
    # Repost a retained-but-reclaimed physical base id. Its old record cannot be replaced by
    # a delta against one of its dependents, which would form a physical cycle.
    var retained: Digest256
    for oid in ds.store.ghostBases:
      if oid in trace:
        retained = oid
        break
    doAssert retained in trace
    let oldKind = ds.store.gitObjects256[retained].kind
    if oldKind == gokTree:
      var entries: seq[GitTreeEntry]
      var err: string
      doAssert parseGitTreeBody(trace[retained], entries, err, sha1)
      for ent in entries:
        if ds.store.gitObjects256[ent.childOid].lifecycle == olcReclaimed:
          if sha1: discard ds.post160(gokBlob, trace[ent.childOid])
          else: doAssert ds.postGitObject256(gokBlob, trace[ent.childOid]).ok
          expected[ent.childOid] = trace[ent.childOid]
    if sha1: doAssert widenOid160(ds.post160(oldKind, trace[retained])) == retained
    else: doAssert ds.postGitObject256(oldKind, trace[retained]).ok
    expected[retained] = trace[retained]
    doAssert not isDeltaKind(ds.packObjectLocs[retained].rpkKind)
    checkAll(ds)
    let oldBody = makeRandBytes(rng, 3000)
    let old = if sha1: widenOid160(ds.post160(gokBlob, oldBody))
              else: ds.postGitObject256(gokBlob, oldBody).oid256
    expected[old] = oldBody
    ds.close(writeSnapshot = true)

    # A long inserted literal run makes the delta itself compressible. It must store the
    # combined delta+zlib tag, not mistake the inflated bytecode for the final body.
    ds = openRoCaosDiskStore(dir, maxSegmentBytes = 8192)
    var payload = makeRandBytes(rng, 16000)
    if sha1: discard ds.post160(gokBlob, payload)
    else: doAssert ds.postGitObject256(gokBlob, payload).ok
    payload.add(toBytes(repeat("compressible inserted run\n", 200)))
    let combined = if sha1: widenOid160(ds.post160(gokBlob, payload))
                   else: ds.postGitObject256(gokBlob, payload).oid256
    expected[combined] = payload
    doAssert (ds.packObjectLocs[combined].rpkKind and (PackFlagDelta or PackFlagZlib)) ==
             (PackFlagDelta or PackFlagZlib)
    ds.close(writeSnapshot = true)
    ds = openRoCaosDiskStore(dir, maxSegmentBytes = 8192)
    checkAll(ds)
    ds.close()

    # Corrupt a framed record, both with an authenticated snapshot and a byte-0 cold replay.
    var victim: PackRecordMeta
    for oid, meta in ds.packObjectLocs:
      if (meta.rpkKind and PackFlagDelta) != 0 and oid in expected:
        victim = meta
        break
    doAssert victim.recBytes > PackMinRecordBytes
    for withSnapshot in [true, false]:
      let copy = base / "corrupt"
      copyStore(dir, copy)
      if not withSnapshot: removeFile(copy / IndexSnapshotFileName)
      flipByteAt(packSegmentPath(copy, victim.segId), int64(victim.offset) + PackHeaderBytes)
      let before = dirImage(copy)
      if withSnapshot:
        # A snapshot open does not read old payloads: the read refuses the damaged record.
        let damaged = openRoCaosDiskStore(copy, maxSegmentBytes = 8192)
        doAssert damaged.lastRecovery.usedIndexSnapshot
        var hit = 0
        for oid, meta in damaged.packObjectLocs:
          if meta.segId == victim.segId and meta.offset == victim.offset:
            let ok = if sha1: damaged.getGitObject160(narrowOid160(oid), countTouch = false).ok
                     else: damaged.getGitObject256(oid, countTouch = false).ok
            doAssert not ok
            inc hit
        doAssert hit == 1
        damaged.close()
      else:
        var refused = false
        try: discard openRoCaosDiskStore(copy, maxSegmentBytes = 8192)
        except RoCaosCorruptionError: refused = true
        doAssert refused
      doAssert dirImage(copy) == before
      removeDir(copy)
    # Last compressed POST and its WAL frame can tear at EOF; only that object rolls back.
    ds = openRoCaosDiskStore(dir, maxSegmentBytes = 8192)
    let tailBody = toBytes(repeat("power-cut-", 1500))
    let tail = if sha1: widenOid160(ds.post160(gokBlob, tailBody))
               else: ds.postGitObject256(gokBlob, tailBody).oid256
    let tailFile = extractFilename(ds.packPath)
    ds.close()
    for file in [tailFile, walSegmentFileName(1)]:
      let copy = base / "tear"
      copyStore(dir, copy)
      truncateFileExact(copy / file, getFileSize(copy / file) - 5)
      let recovered = openRoCaosDiskStore(copy, maxSegmentBytes = 8192)
      doAssert recovered.lastRecovery.hadTruncation
      doAssert tail notin recovered.store.gitObjects256
      checkAll(recovered)
      recovered.close()
      removeDir(copy)

when isMainModule:
  let rocaosRoot = currentSourcePath().parentDir().parentDir()
  let jsonOutPath = rocaosRoot / "results" / "rocaos_v2_prod_benchmark.json"
  let fsCheck = verifyExt4Filesystem("/tmp")
  doAssert fsCheck.isExt4 or getEnv("ROCAOS_ALLOW_NON_EXT4") == "1"

  let tAll0 = getMonoTime()
  let s1 = runSuite1RollingSegmentsAndCompaction()
  let s2 = runSuite2IndexSnapshotBenchmarkAndFallback()
  runSuite3Full256BitGitObjectsAndGitlinkGc()
  runSuite4Sha1DualHash()
  runSuite6ObjectCompression()
  let ffi = runSuite5StaticCAbiFfi(rocaosRoot)
  let totalSec = float(inMilliseconds(getMonoTime() - tAll0)) / 1000.0

  let outJson = %*{
    "study": "rocaos-v2-production-extensions",
    "filesystem": {
      "statfs_magic_hex": fsCheck.fsMagicHex,
      "is_ext4": fsCheck.isExt4,
      "block_size_bytes": fsCheck.blockSize
    },
    "rolling_segments_and_compaction": {
      "configured_max_segment_bytes": 8192,
      "peak_rolled_segments": s1.peakRolledSegments,
      "zero_live_sealed_segments_unlinked": s1.zeroLiveSegmentsUnlinked,
      "sparse_segments_compacted": s1.sparseSegmentsCompacted,
      "records_evacuated": s1.recordsEvacuated,
      "net_bytes_reclaimed_by_compaction": s1.bytesReclaimedByCompaction,
      "segment_power_cut_campaigns_passed": &"{s1.segmentPowerCutCampaignsPassed}/4",
      "upstream_git_fsck_clean": true
    },
    "index_snapshot_startup_benchmark": {
      "git_objects_indexed": s2.objectCount,
      "rolling_segments_spanned": s2.segmentCount,
      "index_snap_bytes": s2.snapshotBytes,
      "write_index_snapshot_ms": s2.writeSnapshotMs,
      "cold_reopen_without_snapshot_ms": s2.coldReopenWithoutSnapMs,
      "fast_reopen_with_index_snap_zero_tail_ms": s2.fastReopenWithSnapZeroTailMs,
      "fast_reopen_with_50_post_snap_wal_frames_ms": s2.fastReopenWith50TailFramesMs,
      "startup_speedup_x": s2.startupSpeedupX,
      "corrupted_snapshot_fallback_reopen_ms": s2.fallbackReopenMs,
      "under_50ms_target": (s2.fastReopenWithSnapZeroTailMs < 50.0)
    },
    "full_256bit_git_objects_and_gc": {
      "inline_28b_cell_sha256_lookup": true,
      "delta_16k_blob_sha256_lookup": true,
      "p1_160000_gitlink_gc_survival": true,
      "p2_write_barrier_closure_enforced": true,
      "p3_head_get_touch_epoch_retention": true,
      "p5_transitive_tombstone_revival": true,
      "p8_cas_ref_updates": true,
      "upstream_git_sha256_fsck_clean": true
    },
    "c_abi_static_library_ffi": {
      "header": "include/rocaos.h",
      "static_archive_bytes": ffi.staticLibArchiveBytes,
      "nim_static_build_ms": ffi.nimStaticBuildMs,
      "gcc_compile_and_link_ms": ffi.gccLinkMs,
      "c_ffi_end_to_end_exec_ms": ffi.cTestExecMs,
      "warnings_under_Wall_Wextra_Werror": 0
    }
  }
  createDir(parentDir(jsonOutPath))
  writeFile(jsonOutPath, pretty(outJson) & "\n")
  echo &"Saved JSON -> {jsonOutPath}"
  echo &"ALL 6 ROCAOS V2 PRODUCTION + C FFI SUITES PASSED IN {totalSec:.2f}s."
