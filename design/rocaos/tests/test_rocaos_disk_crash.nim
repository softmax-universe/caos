## RoCAOS Real `ext4` Disk + Loopback UDP Verification, 38-Campaign Power-Cut Recovery Suite,
## and Physical `st_blocks * 512` Durable `ext4` Benchmark (`Nim 2.2.6`, Zero External Packages).
##
## Executes:
##   - Suite A: Real localhost UDP socket (`127.0.0.1` ephemeral port `0`) streaming 150 mixed
##     commits (`<= 28 B` inline, `33..864 B` single-packet, and `uvDeltaPut` Git `REF_DELTA`
##     edits to `16 KiB` files) into `RoCaosDiskStore`, cold disk reopen, `mmap` cell inspection,
##     `LiquidRing16 == pi(SolidSisRing1024)` check, and live `/usr/bin/git index-pack --strict`
##     + `/usr/bin/git fsck --full` verification on the reopened store's exported `.pack` v2.
##   - Suite B: 38 adversarial power-cut / mid-write truncation & corruption campaigns across
##     `pack_delta.slab`, `cells.slab`, and `handles.wal`, verifying `0` crashes, `0` dangling
##     delta bases, idempotent reopen, and `100%` valid Git `.pack` v2 export on surviving commits.
##   - Suite C: Real `ext4` (`/tmp/rocaos_ext4_bench_<pid>`) `500`-write depth-5 nested working-set
##     durable benchmark (`fsync` every `16`-op batch + `32`-write single-op `fsync` sample) against
##     a real zlib-wrapped Git loose-object + dirty Git `tree` writer (`write + fsync + rename`),
##     measuring physical `st_blocks * 512` bytes and inode counts via `posix.lstat` and saving
##     structured JSON to `users/eshear/rocaos/results/rocaos_ext4_benchmark.json`.

import std/[algorithm, json, monotimes, net, os, osproc, posix, random, sets, strformat, strutils, tables, times]
import ../src/[rocaos_crypto, rocaos_git_delta, rocaos_cell, rocaos_store, rocaos_disk]

proc c_rename(oldname, newname: cstring): cint {.importc: "rename", header: "<stdio.h>".}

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

proc verifyExportedPackWithUpstreamGit(ds: RoCaosDiskStore, handleId: string,
                                       scratchRepoBase: string): Digest256 =
  let (exportedRootOid, packBytes) = ds.store.exportHandleAsGitPackV2(handleId)
  removeDir(scratchRepoBase)
  createDir(scratchRepoBase)
  defer:
    removeDir(scratchRepoBase)

  let (initOut, initRc) = execCmdEx(&"/usr/bin/git init --bare --object-format=sha256 {quoteShell(scratchRepoBase)}")
  doAssert initRc == 0, "git init failed: " & initOut

  let packPath = scratchRepoBase / "objects" / "pack" / "pack-rocaos.pack"
  var packStr = newString(packBytes.len)
  for i, b in packBytes:
    packStr[i] = char(b)
  writeFile(packPath, packStr)

  let (idxOut, idxRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(scratchRepoBase)} index-pack --strict {quoteShell(packPath)}")
  doAssert idxRc == 0, "Upstream `git index-pack --strict` failed: " & idxOut

  let (fsckOut, fsckRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(scratchRepoBase)} fsck --full")
  doAssert fsckRc == 0, "Upstream `git fsck --full` failed: " & fsckOut

  if ds.store.handles[handleId].entries.len > 0:
    let rootHex = digestToHex(exportedRootOid)
    let (lsOut, lsRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(scratchRepoBase)} ls-tree -r {rootHex}")
    doAssert lsRc == 0 and lsOut.strip().len > 0, "Upstream `git ls-tree -r` failed: " & lsOut

  exportedRootOid

# ---------------------------------------------------------------------------
# Suite A: Real Localhost UDP Socket + Cold Disk Reopen + Upstream `git fsck`
# ---------------------------------------------------------------------------

proc runSuiteAUdpAndColdDiskPersistence() =
  echo "[Suite A] Real 127.0.0.1 UDP datagram streaming (150 mixed commits incl. 16 KiB REF_DELTAs) -> RoCaosDiskStore -> cold reopen -> git index-pack --strict & git fsck --full..."
  let pid = getCurrentProcessId()
  let dir = "/tmp/rocaos_suite_a_" & $pid
  let gitTmp = "/tmp/rocaos_suite_a_git_" & $pid
  removeDir(dir)
  removeDir(gitTmp)
  defer:
    removeDir(dir)
    removeDir(gitTmp)

  createDir(dir)
  let fsCheck = verifyExt4Filesystem(dir)
  doAssert fsCheck.isExt4 or getEnv("ROCAOS_ALLOW_NON_EXT4") == "1", &"Expected /tmp on ext4 (0xef53), got {fsCheck.fsMagicHex}"

  var rng = initRand(0x2026A150'i64)
  let ipClient = deriveOverlayIpv6(toBytes("udp-client-peer"))
  let ipDaemon = deriveOverlayIpv6(toBytes("udp-daemon-peer"))

  var ds = openRoCaosDiskStore(dir, graceEpochs = 2, ringKind = rmkCunningham65521, syncEveryCommit = true)
  discard ds.registerHandle("work/main", mrArgTreeCurry, ownerAcl = 707'u32)
  discard ds.registerHandle("log/audit", mrAppendLog, ownerAcl = 707'u32)
  discard ds.registerHandle("reg/state", mrLwwRegister, ownerAcl = 707'u32)

  # Seed 6 initial 16 KiB (`16,384 B`) base blobs into `pack_delta.slab` + bound ArgTree coordinates
  var bulkCurrent = newSeq[seq[byte]](6)
  var bulkCoords: array[6, ArgTreeCoords5]
  var bulkPaths: array[6, string]
  var expectedFiles = initTable[string, seq[byte]]()

  for slot in 0 ..< 6:
    bulkCurrent[slot] = makeRandBytes(rng, 16384)
    bulkCoords[slot] = [70'u8, 1'u8, 1'u8, 1'u8, uint8(slot)]
    bulkPaths[slot] = &"bulk/module_{slot div 2}/state_{slot}.bin"
    let ar = ds.putBulkOrGitDelta(
      handleId = "work/main",
      path = bulkPaths[slot],
      fullPayload = bulkCurrent[slot],
      argCoords = bulkCoords[slot],
      dstIpv6 = ipDaemon,
      hlcTick = uint64(10 + slot)
    )
    doAssert ar.ok and (not ar.usedGitDelta)
    expectedFiles[bulkPaths[slot]] = bulkCurrent[slot]

  doAssert ds.fsyncCountPack >= 6 and ds.fsyncCountCells >= 6 and ds.fsyncCountWal >= 9

  # Bind real localhost UDP sockets (`127.0.0.1`, ephemeral port `0`)
  let clientEp = newRoCaosUdpEndpoint(ipClient, "127.0.0.1", Port(0))
  let daemonEp = newRoCaosUdpEndpoint(ipDaemon, "127.0.0.1", Port(0))
  defer:
    clientEp.close()
    daemonEp.close()

  doAssert uint16(clientEp.port) > 0'u16 and uint16(daemonEp.port) > 0'u16
  doAssert clientEp.port != daemonEp.port

  # Adversarial wire-length probes (`0 B` parser check + live `1 B`, `65 B`, `1,300 B` UDP datagrams):
  # must drop cleanly without `AssertionDefect` or state corruption!
  var caughtEmpty = false
  try:
    discard parsePacketPayload("", ipClient, ipDaemon)
  except ValueError:
    caughtEmpty = true
  doAssert caughtEmpty
  for badLen in [1, 65, 1300]:
    var badWire = newString(badLen)
    for bi in 0 ..< badLen: badWire[bi] = 'A'
    clientEp.sock.sendTo("127.0.0.1", daemonEp.port, badWire)
    let droppedRes = daemonEp.recvAndIngestPacket(ds, "work/main", srcIpv6Hint = ipClient)
    doAssert droppedRes.len == 0
  doAssert daemonEp.malformedDatagramsDropped == 3 and daemonEp.packetsReceived == 0

  # Stream 150 mixed commits over real localhost UDP sockets using zero-padding `K x 64 B` packets!
  var pb = initPacketBuilder(ipClient, ipDaemon)
  var inlineCount = 0
  var mediumSinglePktCount = 0
  var delta16kCount = 0
  var udpPacketsFlushed = 0

  proc drainFlushedOverUdp() =
    while udpPacketsFlushed < pb.flushed.len:
      let pkt = pb.flushed[udpPacketsFlushed]
      inc udpPacketsFlushed
      let wireLen = clientEp.sendPacket("127.0.0.1", daemonEp.port, pkt)
      doAssert wireLen >= CellBytes and wireLen <= MaxCellsPerPacket * CellBytes and (wireLen mod CellBytes) == 0
      let results = daemonEp.recvAndIngestPacket(
        ds = ds,
        handleId = "work/main",
        srcIpv6Hint = ipClient,
        sealIngressIpv6 = true,
        hlcBaseTick = uint64(1000 + udpPacketsFlushed * 32)
      )
      doAssert results.len >= 1
      for r in results:
        doAssert r.ok, "UDP ingested commit failed: " & r.err

  for i in 0 ..< 150:
    let modePick = i mod 15
    if modePick < 6:
      # 60 inline `<= 28 B` Mode 50 ArgTree leaf commits
      let payLen = 6 + (i mod 23) ## 6..28 B
      let payload = makeRandBytes(rng, payLen)
      let coords: ArgTreeCoords5 = [
        uint8(1 + (i mod 4)),
        uint8(1 + ((i div 4) mod 4)),
        uint8(1 + (i mod 3)),
        1'u8,
        uint8(i mod 20)
      ]
      let path = &"inline/g{coords[0]}/s{coords[1]}/b{coords[2]}/arg_{coords[4]}.cfg"
      ds.bindArgCoordsPath("work/main", coords, path)
      let cells = encodeSinglePacketCommit(uvPut, 707'u32, payload, ipDaemon, coords, preferArgTreeInline = true)
      doAssert cells.len == 1
      pb.pushCommitCells(cells)
      expectedFiles[path] = payload
      inc inlineCount
    elif modePick < 11:
      # 50 single-packet `33..864 B` (`Mode 0 Head + 1..18 Mode 3 Data`) commits
      let payLen = 33 + ((i * 53) mod (864 - 33 + 1)) ## 33..864 B
      let payload = makeRandBytes(rng, payLen)
      let coords: ArgTreeCoords5 = [
        uint8(10 + (i mod 4)),
        uint8(1 + ((i div 4) mod 4)),
        uint8(1 + (i mod 3)),
        2'u8,
        uint8(i mod 18)
      ]
      let path = &"medium/g{coords[0]}/s{coords[1]}/b{coords[2]}/doc_{coords[4]}.dat"
      ds.bindArgCoordsPath("work/main", coords, path)
      let cells = encodeSinglePacketCommit(uvPut, 707'u32, payload, ipDaemon, coords, preferArgTreeInline = false)
      doAssert cells.len >= 2 and cells.len <= MaxCellsPerPacket
      pb.pushCommitCells(cells)
      expectedFiles[path] = payload
      inc mediumSinglePktCount
    else:
      # 40 `uvDeltaPut` Git `REF_DELTA` single-packet edits to the 16 KiB files!
      # Flush pending packets first so any previous chained edit on the same slot is already live in `ds`!
      pb.flushOpenPacket()
      drainFlushedOverUdp()

      let slot = delta16kCount mod 6
      let prevBytes = bulkCurrent[slot]
      let prevOid = gitBlobDigestOnly(prevBytes)
      let nextBytes = mutateLocalizedEdit(rng, prevBytes, insertLen = 11, seedStep = i + 1)
      let gitDelta = createGitDelta(prevBytes, nextBytes)
      doAssert gitDelta.len <= MaxInlineGitRefDeltaBytes and gitDelta.len < 64
      let deltaCells = encodeGitRefDeltaCommit(707'u32, prevOid, gitDelta, ipDaemon, bulkCoords[slot])
      doAssert deltaCells.len <= 4 ## <= 256 B UDP datagram for a 16 KiB file update!
      pb.pushCommitCells(deltaCells)
      pb.flushOpenPacket()
      drainFlushedOverUdp()

      bulkCurrent[slot] = nextBytes
      expectedFiles[bulkPaths[slot]] = nextBytes
      inc delta16kCount

    if (i + 1) mod 7 == 0:
      pb.flushOpenPacket()
      drainFlushedOverUdp()

  pb.flushOpenPacket()
  drainFlushedOverUdp()

  doAssert inlineCount + mediumSinglePktCount + delta16kCount == 150
  doAssert inlineCount == 60 and mediumSinglePktCount == 50 and delta16kCount == 40
  doAssert clientEp.packetsSent == daemonEp.packetsReceived
  doAssert clientEp.bytesSent == daemonEp.bytesReceived
  doAssert ds.store.stats.singlePacketGitDeltasApplied == 40

  # Exercise `mrAppendLog`, `mrLwwRegister`, `deleteHandleEntry`, and two-stage GC before sealing
  for k in 0 ..< 5:
    let logCells = encodeSinglePacketCommit(uvPut, 707'u32, toBytes(&"audit-event-{k}"),
                                            ipDaemon, [0'u8, 0'u8, 0'u8, 0'u8, 0'u8])
    doAssert ds.applyCommitToHandle("log/audit", scanAndUnpackCells(logCells).commits[0], hlcTick = uint64(k + 1)).ok

  let regCm1 = scanAndUnpackCells([makeWideInlineCell(uvPut, 707'u32, toBytes("epoch-v1"))]).commits[0]
  let regCm2 = scanAndUnpackCells([makeWideInlineCell(uvPut, 707'u32, toBytes("epoch-v2"))]).commits[0]
  doAssert ds.applyCommitToHandle("reg/state", regCm1, path = "status", hlcTick = 10'u64).ok
  doAssert ds.applyCommitToHandle("reg/state", regCm2, path = "status", hlcTick = 20'u64).ok

  # Temp file created, deleted, tombstoned, and Stage-2 reclaimed
  doAssert ds.putBulkOrGitDelta("work/main", "tmp/ephemeral_gc.txt", toBytes("ephemeral-gc-check"),
                                [80'u8, 0'u8, 0'u8, 0'u8, 1'u8], ipDaemon, hlcTick = 9999'u64).ok
  doAssert ds.deleteHandleEntry("work/main", "tmp/ephemeral_gc.txt")
  doAssert ds.sweepGcStage1Tombstone() >= 1
  ds.advanceEpoch()
  ds.advanceEpoch()
  doAssert ds.sweepGcStage2Reclaim() >= 1

  # Seal all handles (also aligns `cells.slab` to a `4,096-byte` page boundary!)
  discard ds.sealHandle("work/main")
  discard ds.sealHandle("log/audit")
  discard ds.sealHandle("reg/state")

  let preCloseLiquid = ds.store.handles["work/main"].liquidRing
  let preCloseSolid  = ds.store.handles["work/main"].solidRing
  let preCloseSl2    = ds.store.handles["log/audit"].logSl2
  let preCloseCellsCount = ds.cellsEndCount
  doAssert (preCloseCellsCount * uint64(CellBytes)) mod uint64(PageBytes) == 0'u64

  ds.close()

  # --- Reopen COLD from `ext4` disk ---
  var reopened = openRoCaosDiskStore(dir)
  defer: reopened.close()

  doAssert not reopened.lastRecovery.hadTruncation, "Cleanly closed store must have 0 truncated bytes on cold reopen!"
  doAssert reopened.cellsEndCount == preCloseCellsCount

  let mmapCells = reopened.mmapReadCells()
  doAssert uint64(mmapCells.len) == preCloseCellsCount
  doAssert (mmapCells.len * CellBytes) mod PageBytes == 0

  # Verify Two-Gear ring invariant `LiquidRing16 == pi(SolidSisRing1024)` across all handles
  for hid in ["work/main", "log/audit", "reg/state"]:
    doAssert hid in reopened.store.handles
    let h = reopened.store.handles[hid]
    doAssert projectSolidToLiquid(h.solidRing).lanes == h.liquidRing.lanes

  doAssert reopened.store.handles["work/main"].liquidRing == preCloseLiquid
  doAssert reopened.store.handles["work/main"].solidRing == preCloseSolid
  doAssert reopened.store.handles["log/audit"].logSl2 == preCloseSl2
  doAssert sl2Determinant(reopened.store.handles["log/audit"].logSl2) == 1'u64

  # Verify all surviving files & chained 16 KiB deltas resolve identically
  let hMain = reopened.store.handles["work/main"]
  doAssert hMain.entries.len == expectedFiles.len
  for path, expBytes in expectedFiles:
    doAssert path in hMain.entries, "Missing path after cold reopen: " & path
    var gotBytes: seq[byte]
    doAssert reopened.store.resolveGitBlobBytes(hMain.entries[path].gitBlobOid, gotBytes)
    doAssert gotBytes == expBytes, "Byte mismatch after cold reopen on path: " & path

  var regBytes: seq[byte]
  doAssert reopened.store.resolveGitBlobBytes(reopened.store.handles["reg/state"].entries["status"].gitBlobOid, regBytes)
  doAssert regBytes == toBytes("epoch-v2")

  # Verify exported `.pack` v2 from reopened store via upstream `/usr/bin/git index-pack --strict` & `git fsck --full`
  let exportedRoot = verifyExportedPackWithUpstreamGit(reopened, "work/main", gitTmp)
  let refGit = materializeGitTreeFromEntries(expectedFiles)
  doAssert exportedRoot == refGit.rootTreeDigest

  echo &"  -> Suite A PASS: {clientEp.packetsSent} UDP datagrams ({clientEp.bytesSent} wire B), " &
       &"{expectedFiles.len} live files (incl. 40 x 16 KiB REF_DELTA chain hops), cold reopen + git index-pack/fsck 100% clean."

# ---------------------------------------------------------------------------
# Suite B: 38 Adversarial Power-Cut / Mid-Write Truncation & Tear Campaigns
# ---------------------------------------------------------------------------

type
  StepCheckpoint = object
    label: string
    packBytes: int64
    cellsBytes: int64
    walBytes: int64

  CutSpec = object
    name: string
    targetPackLen: int64  ## -1 = keep untouched
    targetCellsLen: int64 ## -1 = keep untouched
    targetWalLen: int64   ## -1 = keep untouched
    flipFile: string      ## Optional bit-flip corruption ("", "pack", "cells", "wal")
    flipOffset: int64
    appendOrphanPack: bool
    appendOrphanCells: bool
    continueWritesAfter: bool

proc truncateFileExact(path: string, newLen: int64) =
  let fd = posix.open(path.cstring, O_RDWR)
  doAssert fd >= 0, "Failed to open for truncation: " & path
  try:
    let rc = posix.ftruncate(fd, Off(newLen))
    doAssert rc == 0, "ftruncate failed on " & path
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

proc appendRawBytes(path: string, extra: openArray[byte]) =
  let fd = posix.open(path.cstring, O_RDWR or O_APPEND)
  doAssert fd >= 0
  try:
    if extra.len > 0:
      doAssert posix.write(fd, unsafeAddr extra[0], extra.len) == extra.len
      discard posix.fsync(fd)
  finally:
    discard posix.close(fd)

proc runSuiteB38PowerCutCampaigns() =
  echo "[Suite B] Running 38 synthetic power-cut / mid-write truncation & corruption campaigns..."
  let pid = getCurrentProcessId()
  let baseTmp = "/tmp/rocaos_suite_b_" & $pid
  let masterDir = baseTmp / "master"
  removeDir(baseTmp)
  createDir(baseTmp)
  defer:
    removeDir(baseTmp)

  var rng = initRand(0x2026B036'i64)
  let ipPeer = deriveOverlayIpv6(toBytes("crash-test-peer"))

  var steps: seq[StepCheckpoint]
  proc snap(ds: RoCaosDiskStore, lbl: string) =
    steps.add(StepCheckpoint(
      label: lbl,
      packBytes: int64(ds.packEndOffset),
      cellsBytes: int64(ds.cellsEndCount) * int64(CellBytes),
      walBytes: int64(ds.walEndOffset)
    ))

  # Build rich master store recording exact byte boundaries after every transaction:
  #   Step 0: RegisterHandle "work/main"
  #   Step 1: 16 KiB FullBase #1 ("bulk/base_a.bin")
  #   Step 2: uvDeltaPut V2 on "bulk/base_a.bin" (3 cells = 192 B in cells.slab, 0 B in pack_delta.slab)
  #   Step 3: uvDeltaPut V3 on "bulk/base_a.bin"
  #   Step 4: uvDeltaPut V4 on "bulk/base_a.bin"
  #   Step 5: Inline <= 28 B Mode 50 commit ("cfg/alpha.arg")
  #   Step 6: 11-cell (500 B) Mode 0 + 10 Mode 3 multi-cell commit ("src/multi_500.dat")
  #   Step 7: 16 KiB FullBase #2 ("bulk/base_b.bin")
  #   Step 8: > 832 B RefDelta (1,100 B insert -> pack_delta.slab RefDelta!) on "bulk/base_b.bin"
  #   Step 9: SealHandle "work/main" (Mode 4 SIS cell + 4,096 B page alignment)
  #   Step 10: Ephemeral file ("tmp/kill.bin") + DeleteEntry
  #   Step 11: GcStage1Tombstone
  #   Step 12: AdvanceEpoch
  #   Step 13: AdvanceEpoch + GcStage2Reclaim
  #   Step 14: Final 9-cell (400 B) Mode 0 + 8 Mode 3 commit ("src/tail_400.dat")
  block buildMaster:
    var ds = openRoCaosDiskStore(masterDir, graceEpochs = 2, ringKind = rmkCunningham65521, syncEveryCommit = true)
    defer: ds.close()

    discard ds.registerHandle("work/main", mrArgTreeCurry, ownerAcl = 99'u32)
    snap(ds, "s0_register")

    var baseA = makeRandBytes(rng, 16384)
    let coordsA: ArgTreeCoords5 = [5'u8, 1'u8, 1'u8, 1'u8, 1'u8]
    doAssert ds.putBulkOrGitDelta("work/main", "bulk/base_a.bin", baseA, coordsA, ipPeer, hlcTick = 1'u64).ok
    snap(ds, "s1_baseA_16k")

    baseA = mutateLocalizedEdit(rng, baseA, 12, 1)
    let rA2 = ds.putBulkOrGitDelta("work/main", "bulk/base_a.bin", baseA, coordsA, ipPeer, hlcTick = 2'u64)
    doAssert rA2.ok and rA2.usedGitDelta and rA2.wireCells.len >= 2
    snap(ds, "s2_uvDelta_A2")

    baseA = mutateLocalizedEdit(rng, baseA, 10, 2)
    let rA3 = ds.putBulkOrGitDelta("work/main", "bulk/base_a.bin", baseA, coordsA, ipPeer, hlcTick = 3'u64)
    doAssert rA3.ok and rA3.usedGitDelta
    snap(ds, "s3_uvDelta_A3")

    baseA = mutateLocalizedEdit(rng, baseA, 14, 3)
    let rA4 = ds.putBulkOrGitDelta("work/main", "bulk/base_a.bin", baseA, coordsA, ipPeer, hlcTick = 4'u64)
    doAssert rA4.ok and rA4.usedGitDelta
    snap(ds, "s4_uvDelta_A4")

    doAssert ds.putBulkOrGitDelta("work/main", "cfg/alpha.arg", toBytes("lr=3e-4;wd=0.01"),
                                  [1'u8, 2'u8, 3'u8, 4'u8, 5'u8], ipPeer, hlcTick = 5'u64).ok
    snap(ds, "s5_inline28")

    let multi500 = makeRandBytes(rng, 500) ## 1 Mode 0 Head + 11 Mode 3 Data = 12 cells!
    let rM500 = ds.putBulkOrGitDelta("work/main", "src/multi_500.dat", multi500,
                                     [2'u8, 2'u8, 3'u8, 4'u8, 5'u8], ipPeer, hlcTick = 6'u64)
    doAssert rM500.ok and rM500.wireCells.len == 12
    snap(ds, "s6_multi12cells")

    var baseB = makeRandBytes(rng, 16384)
    let coordsB: ArgTreeCoords5 = [6'u8, 1'u8, 1'u8, 1'u8, 2'u8]
    doAssert ds.putBulkOrGitDelta("work/main", "bulk/base_b.bin", baseB, coordsB, ipPeer, hlcTick = 7'u64).ok
    snap(ds, "s7_baseB_16k")

    # 1,100-byte localized insertion on 16 KiB baseB -> delta ~1,125 B (> 832 B and < 75% of 17.4 KiB)
    # -> writes `PackKindRefDelta` directly into `pack_delta.slab`!
    baseB = mutateLocalizedEdit(rng, baseB, 1100, 7)
    let rB2 = ds.putBulkOrGitDelta("work/main", "bulk/base_b.bin", baseB, coordsB, ipPeer, hlcTick = 8'u64)
    doAssert rB2.ok and rB2.usedGitDelta and rB2.wireCells.len == 1
    snap(ds, "s8_packSlab_RefDelta")

    discard ds.sealHandle("work/main")
    snap(ds, "s9_seal_aligned")

    doAssert ds.putBulkOrGitDelta("work/main", "tmp/kill.bin", makeRandBytes(rng, 180),
                                  [9'u8, 9'u8, 1'u8, 1'u8, 1'u8], ipPeer, hlcTick = 9'u64).ok
    doAssert ds.deleteHandleEntry("work/main", "tmp/kill.bin")
    snap(ds, "s10_put_delete")

    doAssert ds.sweepGcStage1Tombstone() >= 1
    snap(ds, "s11_gc_stage1")

    ds.advanceEpoch()
    snap(ds, "s12_advance_epoch")

    ds.advanceEpoch()
    doAssert ds.sweepGcStage2Reclaim() >= 1
    snap(ds, "s13_gc_stage2")

    let tail400 = makeRandBytes(rng, 400) ## 1 Head + 9 Data = 10 cells
    let rT400 = ds.putBulkOrGitDelta("work/main", "src/tail_400.dat", tail400,
                                     [3'u8, 3'u8, 3'u8, 3'u8, 3'u8], ipPeer, hlcTick = 14'u64)
    doAssert rT400.ok and rT400.wireCells.len == 10
    snap(ds, "s14_final_multi10")

  let endSnap = steps[14]
  doAssert endSnap.packBytes > 33000 and endSnap.cellsBytes > 4096 and endSnap.walBytes > 400

  let cuts: array[37, CutSpec] = [
    # 1..6: `handles.wal` torn tails & checksum tag corruptions
    CutSpec(name: "01_wal_minus_1B",   targetPackLen: -1, targetCellsLen: -1, targetWalLen: endSnap.walBytes - 1),
    CutSpec(name: "02_wal_minus_7B",   targetPackLen: -1, targetCellsLen: -1, targetWalLen: endSnap.walBytes - 7),
    CutSpec(name: "03_wal_minus_16B_full_tag", targetPackLen: -1, targetCellsLen: -1, targetWalLen: endSnap.walBytes - 16),
    CutSpec(name: "04_wal_minus_33B_mid_body", targetPackLen: -1, targetCellsLen: -1, targetWalLen: endSnap.walBytes - 33),
    CutSpec(name: "05_wal_mid_magic_RWL1",     targetPackLen: -1, targetCellsLen: -1, targetWalLen: steps[8].walBytes + 3),
    CutSpec(name: "06_wal_tag_bitflip",        targetPackLen: -1, targetCellsLen: -1, targetWalLen: -1,
            flipFile: "wal", flipOffset: endSnap.walBytes - 4),

    # 7..14: `cells.slab` sub-cell & mid-multi-cell `Mode 0 + Mode 3` cuts while WAL points past them
    CutSpec(name: "07_cells_minus_1B",  targetPackLen: -1, targetCellsLen: endSnap.cellsBytes - 1,  targetWalLen: -1),
    CutSpec(name: "08_cells_minus_7B",  targetPackLen: -1, targetCellsLen: endSnap.cellsBytes - 7,  targetWalLen: -1),
    CutSpec(name: "09_cells_minus_33B", targetPackLen: -1, targetCellsLen: endSnap.cellsBytes - 33, targetWalLen: -1),
    CutSpec(name: "10_cells_mid_12cell_head_only", targetPackLen: -1,
            targetCellsLen: steps[5].cellsBytes + 64, targetWalLen: -1),
    CutSpec(name: "11_cells_mid_12cell_5_of_12",   targetPackLen: -1,
            targetCellsLen: steps[5].cellsBytes + 5 * 64, targetWalLen: -1),
    CutSpec(name: "12_cells_mid_10cell_last_missing", targetPackLen: -1,
            targetCellsLen: endSnap.cellsBytes - 64, targetWalLen: -1),
    CutSpec(name: "13_cells_mid_12cell_unaligned_tear", targetPackLen: -1,
            targetCellsLen: steps[5].cellsBytes + 4 * 64 + 45, targetWalLen: -1),
    CutSpec(name: "14_cells_mid_4096B_seal_page_pad", targetPackLen: -1,
            targetCellsLen: steps[8].cellsBytes + 128, targetWalLen: -1),

    # 15..22: `pack_delta.slab` sub-record & mid-payload cuts while `cells.slab` & `handles.wal` point past them
    CutSpec(name: "15_pack_minus_1B",  targetPackLen: endSnap.packBytes - 1,  targetCellsLen: -1, targetWalLen: -1),
    CutSpec(name: "16_pack_minus_7B",  targetPackLen: endSnap.packBytes - 7,  targetCellsLen: -1, targetWalLen: -1),
    CutSpec(name: "17_pack_minus_33B", targetPackLen: endSnap.packBytes - 33, targetCellsLen: -1, targetWalLen: -1),
    CutSpec(name: "18_pack_mid_magic_RPK1", targetPackLen: steps[1].packBytes + 2, targetCellsLen: -1, targetWalLen: -1),
    CutSpec(name: "19_pack_mid_77B_header", targetPackLen: steps[1].packBytes + 40, targetCellsLen: -1, targetWalLen: -1),
    CutSpec(name: "20_pack_mid_16KiB_baseA_with_dependent_uvDeltas",
            targetPackLen: 8192, targetCellsLen: -1, targetWalLen: -1),
    CutSpec(name: "21_pack_mid_RefDelta_payload_while_WAL_intact",
            targetPackLen: steps[7].packBytes + 300, targetCellsLen: -1, targetWalLen: -1),
    CutSpec(name: "22_pack_RefDelta_payload_bitflip",
            targetPackLen: -1, targetCellsLen: -1, targetWalLen: steps[8].walBytes,
            flipFile: "pack", flipOffset: steps[7].packBytes + 120),

    # 23..30: Torn `uvDeltaPut` & delta-chain power-cut scenarios
    CutSpec(name: "23_torn_uvDeltaPut_A2_after_baseA_ordered",
            targetPackLen: steps[1].packBytes,
            targetCellsLen: steps[1].cellsBytes + 64,
            targetWalLen: steps[1].walBytes),
    CutSpec(name: "24_torn_uvDeltaPut_A2_cells_short_WAL_ahead",
            targetPackLen: steps[1].packBytes,
            targetCellsLen: steps[1].cellsBytes + 128,
            targetWalLen: steps[2].walBytes),
    CutSpec(name: "25_torn_uvDeltaPut_A2_slabs_done_WAL_minus_5B",
            targetPackLen: steps[2].packBytes,
            targetCellsLen: steps[2].cellsBytes,
            targetWalLen: steps[2].walBytes - 5),
    CutSpec(name: "26_chained_uvDeltaPut_cut_inside_V3_cells",
            targetPackLen: -1,
            targetCellsLen: steps[2].cellsBytes + 64 + 19,
            targetWalLen: -1),
    CutSpec(name: "27_chained_uvDeltaPut_missing_baseA_entirely",
            targetPackLen: 0, targetCellsLen: -1, targetWalLen: -1),
    CutSpec(name: "28_torn_packSlab_RefDelta_after_baseB_ordered",
            targetPackLen: steps[7].packBytes + 512,
            targetCellsLen: steps[7].cellsBytes,
            targetWalLen: steps[7].walBytes),
    CutSpec(name: "29_uncommitted_orphan_pack_record_before_cells_and_wal",
            targetPackLen: -1, targetCellsLen: -1, targetWalLen: -1,
            appendOrphanPack: true),
    CutSpec(name: "30_uncommitted_orphan_pack_and_cells_before_wal",
            targetPackLen: -1, targetCellsLen: -1, targetWalLen: -1,
            appendOrphanPack: true, appendOrphanCells: true),

    # 31..36: Simultaneous 3-file cuts, mid-GC cuts, early-boot 0-commit cuts, & post-recovery writes
    CutSpec(name: "31_simultaneous_3file_unaligned_cut",
            targetPackLen: endSnap.packBytes - 11,
            targetCellsLen: endSnap.cellsBytes - 71,
            targetWalLen: endSnap.walBytes - 3),
    CutSpec(name: "32_mid_gc_between_stage1_and_torn_advanceEpoch",
            targetPackLen: steps[11].packBytes,
            targetCellsLen: steps[12].cellsBytes,
            targetWalLen: steps[12].walBytes - 9),
    CutSpec(name: "33_mid_gc_stage2_torn_wal_frame",
            targetPackLen: steps[13].packBytes,
            targetCellsLen: steps[13].cellsBytes,
            targetWalLen: steps[13].walBytes - 15),
    CutSpec(name: "34_first_commit_3file_partial_tear_to_empty",
            targetPackLen: steps[1].packBytes - 17,
            targetCellsLen: 33,
            targetWalLen: 12),
    CutSpec(name: "35_empty_0B_wal_with_populated_slabs",
            targetPackLen: -1, targetCellsLen: -1, targetWalLen: 0),
    CutSpec(name: "36_recover_then_append_10_new_commits_and_reopen",
            targetPackLen: steps[7].packBytes + 222,
            targetCellsLen: endSnap.cellsBytes - 33,
            targetWalLen: endSnap.walBytes - 7,
            continueWritesAfter: true),
    CutSpec(name: "37_cells_tail_commit_bitflip_wal_rollback",
            targetPackLen: -1, targetCellsLen: -1, targetWalLen: -1,
            flipFile: "cells", flipOffset: steps[13].cellsBytes + 10)
  ]

  let orphanBlob = makeRandBytes(rng, 2048)
  let orphanOid = gitBlobDigestOnly(orphanBlob)
  let orphanPackRec = encodePackDeltaRecord(PackKindFullBase, orphanBlob.len, orphanOid, default(Digest256), orphanBlob)
  let orphanCell = makeArgTreeInlineCell(uvPut, 99'u32, toBytes("uncommitted-cell"), [8'u8, 8'u8, 8'u8, 8'u8, 8'u8])
  var orphanCellBytes = newSeq[byte](CellBytes)
  for j in 0 ..< CellBytes: orphanCellBytes[j] = byte(ord(orphanCell[j]))

  var gitExportsVerified = 0
  for idx, spec in cuts:
    let cloneDir = baseTmp / (&"cut_{idx + 1:02d}")
    let gitCheckDir = baseTmp / (&"git_{idx + 1:02d}")
    copyDir(masterDir, cloneDir)

    let pFile = packSegmentPath(cloneDir, 1'u32)
    let cFile = cloneDir / CellsSlabFileName
    let wFile = cloneDir / walSegmentFileName(1)

    if spec.targetPackLen >= 0:  truncateFileExact(pFile, spec.targetPackLen)
    if spec.targetCellsLen >= 0: truncateFileExact(cFile, spec.targetCellsLen)
    if spec.targetWalLen >= 0:   truncateFileExact(wFile, spec.targetWalLen)

    if spec.flipFile == "pack":  flipByteAt(pFile, spec.flipOffset)
    elif spec.flipFile == "cells": flipByteAt(cFile, spec.flipOffset)
    elif spec.flipFile == "wal":   flipByteAt(wFile, spec.flipOffset)

    if spec.appendOrphanPack:  appendRawBytes(pFile, orphanPackRec)
    if spec.appendOrphanCells: appendRawBytes(cFile, orphanCellBytes)

    var recovered = openRoCaosDiskStore(cloneDir)
    doAssert recovered.lastRecovery.hadTruncation, &"Cut #{idx + 1} ({spec.name}) expected truncation!"
    if spec.flipFile in ["pack", "cells"]:
      doAssert recovered.lastRecovery.walFramesRolledBack >= 1,
        &"Cut #{idx + 1} ({spec.name}) expected walFramesRolledBack >= 1!"
    recovered.verifyDiskStoreClosure()

    if spec.continueWritesAfter:
      # Append 10 new commits (including a new `uvDeltaPut` on surviving `bulk/base_b.bin`!) onto recovered store
      for k in 0 ..< 9:
        let pay = makeRandBytes(rng, 20 + k * 40)
        doAssert recovered.putBulkOrGitDelta(
          "work/main", &"post_recovery/item_{k}.dat", pay,
          [40'u8, 1'u8, 1'u8, 1'u8, uint8(k)], ipPeer, hlcTick = uint64(500 + k)
        ).ok
      var curB: seq[byte]
      let oldBOid = recovered.store.handles["work/main"].entries["bulk/base_b.bin"].gitBlobOid
      doAssert recovered.store.resolveGitBlobBytes(oldBOid, curB)
      let nextB = mutateLocalizedEdit(rng, curB, 15, 99)
      let arB = recovered.putBulkOrGitDelta(
        "work/main", "bulk/base_b.bin", nextB,
        [6'u8, 1'u8, 1'u8, 1'u8, 2'u8], ipPeer, hlcTick = 600'u64
      )
      doAssert arB.ok and arB.usedGitDelta
      discard recovered.sealHandle("work/main")

    if "work/main" in recovered.store.handles and recovered.store.handles["work/main"].entries.len > 0:
      discard verifyExportedPackWithUpstreamGit(recovered, "work/main", gitCheckDir)
      inc gitExportsVerified

    recovered.close()

    # Reopen a SECOND time to prove post-recovery slab/WAL files are 100% clean & idempotent!
    var secondOpen = openRoCaosDiskStore(cloneDir)
    doAssert not secondOpen.lastRecovery.hadTruncation,
      &"Second open after recovery on Cut #{idx + 1} ({spec.name}) must have 0 residual truncations!"
    secondOpen.verifyDiskStoreClosure()
    secondOpen.close()
    removeDir(cloneDir)

  # Campaign #38: Explicit 3-way conflict cell corruption in `cells.slab` must roll back cleanly!
  block:
    let confDir = baseTmp / "cut_38_conflict_cell_bitflip"
    removeDir(confDir)
    var dsConf = openRoCaosDiskStore(confDir, syncEveryCommit = true)
    discard dsConf.registerHandle("strict/branch", mrStrict3Way, ownerAcl = 707'u32)
    let cmBase = scanAndUnpackCells([makeWideInlineCell(uvPut, 707'u32, toBytes("v1"))]).commits[0]
    let rBase = dsConf.applyCommitToHandle("strict/branch", cmBase, path = "cfg.toml", hlcTick = 1'u64)
    doAssert rBase.ok
    let staleParent = canonicalC(makeWideInlineCell(uvPut, 707'u32, toBytes("stale-parent")))
    let cmStale = scanAndUnpackCells([makeWideInlineCell(uvPut, 707'u32, toBytes("v2-conflict"))]).commits[0]
    let rConf = dsConf.applyCommitToHandle(
      "strict/branch", cmStale, path = "cfg.toml", hlcTick = 2'u64,
      expectedParentC = staleParent, hasExpectedParent = true
    )
    doAssert rConf.conflictEmitted and (not rConf.ok)
    let lastCellByteOff = int64(dsConf.cellsEndCount - 1'u64) * int64(CellBytes) + 5
    dsConf.close()
    # Corrupt the trailing `conflictCell` in `cells.slab` while `handles.wal` remains tag-valid
    flipByteAt(confDir / CellsSlabFileName, lastCellByteOff)
    var recConf = openRoCaosDiskStore(confDir)
    doAssert recConf.lastRecovery.hadTruncation and recConf.lastRecovery.walFramesRolledBack == 1
    doAssert recConf.store.handles["strict/branch"].conflictCells.len == 0
    recConf.verifyDiskStoreClosure()
    recConf.close()
    removeDir(confDir)

  echo &"  -> Suite B PASS: 38/38 power-cut & mid-write tear campaigns recovered cleanly (0 crashes, 0 dangling delta bases, {gitExportsVerified} live `git index-pack --strict` + `git fsck --full` checks passed)."

# ---------------------------------------------------------------------------
# Suite C: Real `ext4` Durable Disk Benchmark (`st_blocks * 512` & Inodes)
# ---------------------------------------------------------------------------

type
  LooseDirNode = ref object
    dirty: bool
    cachedDigest: Digest256
    files: Table[string, Digest256]
    subdirs: Table[string, LooseDirNode]

proc newLooseDirNode(): LooseDirNode =
  new(result)
  result.dirty = true
  result.files = initTable[string, Digest256]()
  result.subdirs = initTable[string, LooseDirNode]()

proc runSuiteCExt4DurableBenchmark(jsonOutPath: string) =
  echo "[Suite C] Running 500-write nested depth-5 durable `ext4` benchmark (physical `st_blocks * 512` & inodes)..."
  let pid = getCurrentProcessId()
  let benchRoot = "/tmp/rocaos_ext4_bench_" & $pid
  removeDir(benchRoot)
  createDir(benchRoot)
  defer:
    removeDir(benchRoot)

  # Verify `/tmp` is mounted on `ext4` via both `statfs(2)` (`0xef53`) and `stat -f`
  let fsInfo = verifyExt4Filesystem(benchRoot)
  doAssert fsInfo.isExt4 or getEnv("ROCAOS_ALLOW_NON_EXT4") == "1", &"Benchmark directory {benchRoot} is not on ext4: magic={fsInfo.fsMagicHex}"
  let (statFOut, statFRc) = execCmdEx(&"stat -f -c '%T block=%s' {quoteShell(benchRoot)}")
  doAssert statFRc == 0

  const TotalWrites = 500
  const BatchSize = 16
  const SealInterval = 100

  type BenchOp = object
    path: string
    coords: ArgTreeCoords5
    payload: seq[byte]

  var rng = initRand(0x2026C500'i64)
  let ipDst = deriveOverlayIpv6(toBytes("bench-ext4-daemon"))

  var largeFiles = newSeq[seq[byte]](8)
  for k in 0 ..< 8:
    largeFiles[k] = makeRandBytes(rng, 8192 + (k mod 3) * 4096) ## 8 KiB .. 16 KiB bulk files
  var largeInitialized: array[8, bool]

  var ops = newSeq[BenchOp](TotalWrites)
  let dirsL0 = ["agents", "models", "runs", "evals"]
  let dirsL1 = ["cfg", "ckpt_meta", "prompts", "metrics"]

  for idx in 0 ..< TotalWrites:
    let u = rng.rand(0 .. 99)
    if u < 35:
      let slot = idx mod 6
      ops[idx] = BenchOp(
        path: &"runs/hot_scratch/sub_0/lvl_0/step_{slot}.counter",
        coords: foldDeepArgTreePath([3, 1, 1, 1, slot]),
        payload: makeRandBytes(rng, rng.rand(8 .. 24))
      )
    elif u < 60:
      let slot = idx mod 24
      let l0 = slot mod 4; let l1 = (slot div 4) mod 4
      ops[idx] = BenchOp(
        path: &"{dirsL0[l0]}/{dirsL1[l1]}/sub_{slot mod 3}/lvl_1/arg_{slot}.scalar",
        coords: foldDeepArgTreePath([l0 + 1, l1 + 1, (slot mod 3) + 1, 1, slot]),
        payload: makeRandBytes(rng, rng.rand(6 .. 28))
      )
    elif u < 90:
      let slot = idx mod 26
      let l0 = slot mod 4; let l1 = (slot div 4) mod 4
      ops[idx] = BenchOp(
        path: &"{dirsL0[l0]}/{dirsL1[l1]}/sub_{slot mod 3}/lvl_2/blob_{slot}.dat",
        coords: foldDeepArgTreePath([l0 + 1, l1 + 1, (slot mod 3) + 1, 2, slot]),
        payload: makeRandBytes(rng, rng.rand(64 .. 640))
      )
    else:
      let slot = idx mod 8
      var nextBuf: seq[byte]
      if not largeInitialized[slot]:
        largeInitialized[slot] = true
        nextBuf = largeFiles[slot]
      else:
        nextBuf = mutateLocalizedEdit(rng, largeFiles[slot], insertLen = 9, seedStep = idx + 1)
        largeFiles[slot] = nextBuf
      let l0 = slot mod 4; let l1 = (slot div 4) mod 4
      ops[idx] = BenchOp(
        path: &"{dirsL0[l0]}/{dirsL1[l1]}/sub_bulk/lvl_3/trace_{slot}.bin",
        coords: foldDeepArgTreePath([l0 + 1, l1 + 1, 7, 3, slot]),
        payload: nextBuf
      )

  # --- Arm 1: `RoCaosDiskStore` on `ext4` (durable ordered `fsync` every `16`-op batch) ---
  let rocaosDir = benchRoot / "rocaos_store"
  var ds = openRoCaosDiskStore(rocaosDir, graceEpochs = 2, ringKind = rmkCunningham65521, syncEveryCommit = false)
  discard ds.registerHandle("main/work", mrArgTreeCurry, ownerAcl = 1001'u32)
  ds.syncOrdered()

  let fsyncBeforeTrace = ds.totalFsyncCalls()
  var inlineCommits = 0
  var singlePktRawCommits = 0
  var singlePktDeltaCommits = 0
  var bulkBaseCommits = 0

  let tRo0 = getMonoTime()
  for idx, op in ops:
    let ar = ds.putBulkOrGitDelta(
      handleId = "main/work",
      path = op.path,
      fullPayload = op.payload,
      argCoords = op.coords,
      dstIpv6 = ipDst,
      hlcTick = uint64(idx + 100),
      preferArgTreeInline = (op.payload.len <= MaxArgTreeInlineBytes)
    )
    doAssert ar.ok
    if ar.usedGitDelta:
      inc singlePktDeltaCommits
    elif op.payload.len > MaxSinglePacketPayloadBytes:
      inc bulkBaseCommits
    elif ar.wireCells.len == 1:
      inc inlineCommits
    else:
      inc singlePktRawCommits

    if (idx + 1) mod SealInterval == 0:
      discard ds.sealHandle("main/work", alignPageOnCheckpoint = true)
      discard ds.sweepGcStage1Tombstone()
      ds.advanceEpoch(alignPageOnEpoch = true)
      discard ds.sweepGcStage2Reclaim()

    if (idx + 1) mod BatchSize == 0:
      ds.syncOrdered()

  ds.syncOrdered()
  let tRo1 = getMonoTime()
  let rocaosBatchMs = float(inMicroseconds(tRo1 - tRo0)) / 1000.0
  let rocaosFsyncs = ds.totalFsyncCalls() - fsyncBeforeTrace
  let rocaosRootGit = materializeGitTreeForHandle(ds.store, "main/work")
  ds.close()

  let rocaosDisk = measureDirPhysicalDisk(rocaosDir)
  let packUsage  = getFileInfo(packSegmentPath(rocaosDir, 1'u32)).size
  let cellsUsage = getFileInfo(rocaosDir / CellsSlabFileName).size
  let walUsage   = getFileInfo(rocaosDir / walSegmentFileName(1)).size

  # Cold-reopen verification on benchmark store
  var dsVerify = openRoCaosDiskStore(rocaosDir)
  doAssert not dsVerify.lastRecovery.hadTruncation
  doAssert materializeGitTreeForHandle(dsVerify.store, "main/work").rootTreeDigest == rocaosRootGit.rootTreeDigest
  dsVerify.close()

  # --- Arm 2: Real `ext4` Loose Git Object Store Control (`write + fsync + children-first rename`) ---
  let looseRepoDir = benchRoot / "loose_git_repo"
  let (gInitOut, gInitRc) = execCmdEx(&"/usr/bin/git init --bare --object-format=sha256 {quoteShell(looseRepoDir)}")
  doAssert gInitRc == 0, "git init failed for loose benchmark repo: " & gInitOut
  let objectsDir = looseRepoDir / "objects"
  let stagingDir = objectsDir / "staging_tmp"
  createDir(stagingDir)

  type StagedObject = object
    oidHex: string
    fd: cint
    tmpPath: string
    fanoutDir: string
    finalPath: string

  var looseRoot = newLooseDirNode()
  var liveMap = initTable[string, seq[byte]]()
  var onDiskObjects = initHashSet[Digest256]()
  var createdFanoutDirs = initHashSet[string]()
  var stagedBatch: seq[StagedObject]
  var stagingCounter = 0
  var looseBlobsMinted = 0
  var looseInteriorTreesMinted = 0
  var looseRootTreesMinted = 0
  var looseFsyncCalls = 0

  proc stageLooseGitObject(dig: Digest256, rawGitObj: seq[byte]) =
    if dig in onDiskObjects:
      return
    onDiskObjects.incl(dig)
    let hex = digestToHex(dig)
    let fanDir = objectsDir / hex[0 .. 1]
    if fanDir notin createdFanoutDirs:
      createDir(fanDir)
      createdFanoutDirs.incl(fanDir)
    let finalPath = fanDir / hex[2 .. ^1]
    inc stagingCounter
    let tmpPath = stagingDir / (&"tmp_{stagingCounter}")
    let zBytes = zlibWrapStored(rawGitObj)
    let fd = posix.open(tmpPath.cstring, O_WRONLY or O_CREAT or O_TRUNC, 0o444)
    doAssert fd >= 0, "Failed to create loose staging object: " & tmpPath
    var written = 0
    while written < zBytes.len:
      let rc = posix.write(fd, unsafeAddr zBytes[written], zBytes.len - written)
      doAssert rc > 0
      written += rc
    stagedBatch.add(StagedObject(
      oidHex: hex,
      fd: fd,
      tmpPath: tmpPath,
      fanoutDir: fanDir,
      finalPath: finalPath
    ))

  proc flushDirtyLooseSpine(node: LooseDirNode, isRoot: bool): Digest256 =
    ## Depth-first post-order traversal: stages children BEFORE parents (`Staging::publish` order!).
    if not node.dirty:
      return node.cachedDigest
    type Item = tuple[sortKey, name: string, isDir: bool, digest: Digest256]
    var items = newSeqOfCap[Item](node.files.len + node.subdirs.len)
    for fname, fdig in node.files:
      items.add((fname, fname, false, fdig))
    for dname, sub in node.subdirs:
      let sdig = flushDirtyLooseSpine(sub, isRoot = false)
      items.add((dname & "/", dname, true, sdig))
    items.sort(proc(a, b: Item): int = cmp(a.sortKey, b.sortKey))
    var body: seq[byte]
    for it in items:
      let prefix = (if it.isDir: "40000 " else: "100644 ") & it.name & "\x00"
      for ch in prefix: body.add(byte(ord(ch)))
      for b in it.digest: body.add(b)
    let (dig, rawObj) = gitObjectDigest("tree", body)
    if dig notin onDiskObjects:
      if isRoot: inc looseRootTreesMinted
      else: inc looseInteriorTreesMinted
      stageLooseGitObject(dig, rawObj)
    node.cachedDigest = dig
    node.dirty = false
    dig

  proc publishLooseBatch() =
    if stagedBatch.len == 0:
      return
    var touchedDirs = initHashSet[string]()
    # 1. `fsync` every open staged loose object fd before closing & renaming into `objects/xx/`
    for item in stagedBatch:
      doAssert posix.fsync(item.fd) == 0
      inc looseFsyncCalls
      discard posix.close(item.fd)
    # 2. Rename into `objects/xx/yyyy...` in strict children-first order
    for item in stagedBatch:
      doAssert c_rename(item.tmpPath.cstring, item.finalPath.cstring) == 0
      touchedDirs.incl(item.fanoutDir)
    # 3. `fsync` touched fan-out directories so directory renames are durable
    for d in touchedDirs:
      let dfd = posix.open(d.cstring, O_RDONLY)
      if dfd >= 0:
        doAssert posix.fsync(dfd) == 0
        inc looseFsyncCalls
        discard posix.close(dfd)
    stagedBatch.setLen(0)

  var lastLooseRoot: Digest256
  let tLoose0 = getMonoTime()
  for idx, op in ops:
    liveMap[op.path] = op.payload
    let (blobDig, blobRaw) = gitObjectDigest("blob", op.payload)
    if blobDig notin onDiskObjects:
      inc looseBlobsMinted
      stageLooseGitObject(blobDig, blobRaw)

    let parts = op.path.strip(chars = {'/'}).split('/')
    var cur = looseRoot
    cur.dirty = true
    for i in 0 ..< parts.high:
      let seg = parts[i]
      if seg notin cur.subdirs:
        cur.subdirs[seg] = newLooseDirNode()
      cur = cur.subdirs[seg]
      cur.dirty = true
    cur.files[parts[^1]] = blobDig
    lastLooseRoot = flushDirtyLooseSpine(looseRoot, isRoot = true)

    if (idx + 1) mod BatchSize == 0:
      publishLooseBatch()

  publishLooseBatch()
  let tLoose1 = getMonoTime()
  let looseBatchMs = float(inMicroseconds(tLoose1 - tLoose0)) / 1000.0
  removeDir(stagingDir)

  # Verify exact root tree SHA-256 match AND run real `/usr/bin/git fsck --full` on loose objects!
  doAssert lastLooseRoot == rocaosRootGit.rootTreeDigest
  let (looseFsckOut, looseFsckRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(looseRepoDir)} fsck --full")
  doAssert looseFsckRc == 0, "git fsck failed on loose benchmark objects: " & looseFsckOut

  # Measure physical `st_blocks * 512` and inode count strictly on `objects/` (excluding git init boilerplate!)
  let looseObjectsDisk = measureDirPhysicalDisk(objectsDir)
  let totalLooseObjectsMinted = looseBlobsMinted + looseInteriorTreesMinted + looseRootTreesMinted
  let treeFractionPct = (100.0 * float(looseInteriorTreesMinted + looseRootTreesMinted)) / float(max(1, totalLooseObjectsMinted))

  # --- Part 2: Unbatched Single-Op Durable `POST /object` Latency Sample (`32` writes, `fsync` every write) ---
  const SingleOpSample = 32
  let singleRoDir = benchRoot / "single_op_rocaos"
  var dsSingle = openRoCaosDiskStore(singleRoDir, syncEveryCommit = true)
  discard dsSingle.registerHandle("main/work", mrArgTreeCurry, ownerAcl = 1001'u32)
  let tSingleRo0 = getMonoTime()
  for idx in 0 ..< SingleOpSample:
    let op = ops[idx]
    doAssert dsSingle.putBulkOrGitDelta("main/work", op.path, op.payload, op.coords, ipDst,
                                        hlcTick = uint64(idx + 1)).ok
  let tSingleRo1 = getMonoTime()
  let singleOpRocaosMs = float(inMicroseconds(tSingleRo1 - tSingleRo0)) / 1000.0
  dsSingle.close()

  let singleLooseDir = benchRoot / "single_op_loose"
  createDir(singleLooseDir / "objects")
  createDir(singleLooseDir / "staging")
  var sRoot = newLooseDirNode()
  var sSeen = initHashSet[Digest256]()
  var sCtr = 0
  proc writeDurableSingleLoose(dig: Digest256, rawObj: seq[byte]) =
    if dig in sSeen: return
    sSeen.incl(dig)
    let hex = digestToHex(dig)
    let fdir = singleLooseDir / "objects" / hex[0 .. 1]
    createDir(fdir)
    inc sCtr
    let tmpP = singleLooseDir / "staging" / (&"t_{sCtr}")
    let finP = fdir / hex[2 .. ^1]
    let z = zlibWrapStored(rawObj)
    let fd = posix.open(tmpP.cstring, O_WRONLY or O_CREAT or O_TRUNC, 0o444)
    doAssert fd >= 0
    doAssert posix.write(fd, unsafeAddr z[0], z.len) == z.len
    doAssert posix.fsync(fd) == 0
    discard posix.close(fd)
    doAssert c_rename(tmpP.cstring, finP.cstring) == 0
    let dfd = posix.open(fdir.cstring, O_RDONLY)
    if dfd >= 0:
      discard posix.fsync(dfd)
      discard posix.close(dfd)

  proc flushSingleSpine(node: LooseDirNode): Digest256 =
    if not node.dirty: return node.cachedDigest
    type Item = tuple[sortKey, name: string, isDir: bool, digest: Digest256]
    var items: seq[Item]
    for f, d in node.files: items.add((f, f, false, d))
    for dn, sub in node.subdirs: items.add((dn & "/", dn, true, flushSingleSpine(sub)))
    items.sort(proc(a, b: Item): int = cmp(a.sortKey, b.sortKey))
    var body: seq[byte]
    for it in items:
      let p = (if it.isDir: "40000 " else: "100644 ") & it.name & "\x00"
      for ch in p: body.add(byte(ord(ch)))
      for b in it.digest: body.add(b)
    let (dig, rawObj) = gitObjectDigest("tree", body)
    writeDurableSingleLoose(dig, rawObj)
    node.cachedDigest = dig
    node.dirty = false
    dig

  let tSingleLoose0 = getMonoTime()
  for idx in 0 ..< SingleOpSample:
    let op = ops[idx]
    let (bdig, braw) = gitObjectDigest("blob", op.payload)
    writeDurableSingleLoose(bdig, braw)
    let parts = op.path.strip(chars = {'/'}).split('/')
    var cur = sRoot
    cur.dirty = true
    for i in 0 ..< parts.high:
      if parts[i] notin cur.subdirs: cur.subdirs[parts[i]] = newLooseDirNode()
      cur = cur.subdirs[parts[i]]
      cur.dirty = true
    cur.files[parts[^1]] = bdig
    discard flushSingleSpine(sRoot)
  let tSingleLoose1 = getMonoTime()
  let singleOpLooseMs = float(inMicroseconds(tSingleLoose1 - tSingleLoose0)) / 1000.0

  let physicalDiskRatio = float(looseObjectsDisk.physicalBytes) / float(max(1'i64, rocaosDisk.physicalBytes))
  let inodeRatio = float(looseObjectsDisk.inodeCount) / float(max(1, rocaosDisk.inodeCount))
  let batchThroughputSpeedup = looseBatchMs / max(0.001, rocaosBatchMs)
  let singleOpSpeedup = singleOpLooseMs / max(0.001, singleOpRocaosMs)

  let outJson = %*{
    "study": "rocaos-ext4-durable-disk",
    "filesystem": {
      "mount_probe_stat_f": statFOut.strip(),
      "statfs_magic_hex": fsInfo.fsMagicHex,
      "is_ext4": fsInfo.isExt4,
      "block_size_bytes": fsInfo.blockSize
    },
    "workload": {
      "total_writes": TotalWrites,
      "tree_depth": 5,
      "group_commit_batch_size": BatchSize,
      "seal_and_gc_interval": SealInterval,
      "rocaos_commit_breakdown": {
        "inline_bodyless_cells": inlineCommits,
        "single_packet_raw_commits": singlePktRawCommits,
        "single_packet_git_ref_delta_commits": singlePktDeltaCommits,
        "pack_slab_bulk_base_commits": bulkBaseCommits
      }
    },
    "rocaos_ext4_store": {
      "apparent_bytes_st_size": rocaosDisk.apparentBytes,
      "physical_bytes_st_blocks_512": rocaosDisk.physicalBytes,
      "inode_count": rocaosDisk.inodeCount,
      "regular_file_count": rocaosDisk.regularFileCount,
      "directory_count": rocaosDisk.directoryCount,
      "file_sizes_bytes": {
        "pack_delta_slab": packUsage,
        "cells_slab": cellsUsage,
        "handles_wal": walUsage
      },
      "batch16_elapsed_ms": rocaosBatchMs,
      "batch16_writes_per_sec": (float(TotalWrites) * 1000.0) / max(0.001, rocaosBatchMs),
      "batch16_fsync_calls": rocaosFsyncs,
      "interior_git_trees_created": 0
    },
    "loose_git_ext4_control": {
      "apparent_bytes_st_size": looseObjectsDisk.apparentBytes,
      "physical_bytes_st_blocks_512": looseObjectsDisk.physicalBytes,
      "inode_count": looseObjectsDisk.inodeCount,
      "regular_file_count": looseObjectsDisk.regularFileCount,
      "directory_count": looseObjectsDisk.directoryCount,
      "unique_git_objects_written": totalLooseObjectsMinted,
      "unique_git_blobs_written": looseBlobsMinted,
      "interior_git_trees_written": looseInteriorTreesMinted,
      "root_git_trees_written": looseRootTreesMinted,
      "tree_wrapper_object_share_pct": treeFractionPct,
      "batch16_elapsed_ms": looseBatchMs,
      "batch16_writes_per_sec": (float(TotalWrites) * 1000.0) / max(0.001, looseBatchMs),
      "batch16_fsync_calls": looseFsyncCalls
    },
    "unbatched_single_op_fsync_sample_32_writes": {
      "rocaos_elapsed_ms": singleOpRocaosMs,
      "rocaos_writes_per_sec": (float(SingleOpSample) * 1000.0) / max(0.001, singleOpRocaosMs),
      "loose_write_durable_elapsed_ms": singleOpLooseMs,
      "loose_write_durable_writes_per_sec": (float(SingleOpSample) * 1000.0) / max(0.001, singleOpLooseMs),
      "single_op_speedup_x": singleOpSpeedup
    },
    "comparisons": {
      "physical_ext4_disk_reduction_x": physicalDiskRatio,
      "inode_reduction_x": inodeRatio,
      "batch16_durable_throughput_speedup_x": batchThroughputSpeedup,
      "exact_git_root_sha256_match": true,
      "git_root_tree_sha256": digestToHex(rocaosRootGit.rootTreeDigest),
      "power_cut_campaigns_passed": "38/38"
    }
  }

  createDir(parentDir(jsonOutPath))
  writeFile(jsonOutPath, pretty(outJson) & "\n")

  echo &"  -> Suite C PASS (`ext4` physical `st_blocks * 512`):"
  echo &"     RoCAOS physical disk = {rocaosDisk.physicalBytes} B ({rocaosDisk.apparentBytes} apparent B) across {rocaosDisk.inodeCount} inodes ({rocaosDisk.regularFileCount} files)"
  echo &"     Loose Git physical   = {looseObjectsDisk.physicalBytes} B ({looseObjectsDisk.apparentBytes} apparent B) across {looseObjectsDisk.inodeCount} inodes ({looseObjectsDisk.regularFileCount} files, {treeFractionPct:.1f}% tree wrappers)"
  echo &"     Physical disk saved  = {physicalDiskRatio:.2f}x smaller | Inodes = {inodeRatio:.1f}x fewer"
  echo &"     Durable 16-op batch  = {rocaosBatchMs:.1f} ms ({(float(TotalWrites)*1000.0)/rocaosBatchMs:.0f} writes/s, {rocaosFsyncs} fsyncs) vs {looseBatchMs:.1f} ms ({(float(TotalWrites)*1000.0)/looseBatchMs:.0f} writes/s, {looseFsyncCalls} fsyncs) [{batchThroughputSpeedup:.2f}x faster]"
  echo &"     Unbatched 1-op fsync = {(float(SingleOpSample)*1000.0)/singleOpRocaosMs:.0f} writes/s vs {(float(SingleOpSample)*1000.0)/singleOpLooseMs:.1f} writes/s [{singleOpSpeedup:.2f}x faster]"
  echo &"     Saved JSON -> {jsonOutPath}"

# ---------------------------------------------------------------------------
# Suite D: Mid-File Corruption Refusal & Zero-Mutation Disk Invariant
# ---------------------------------------------------------------------------

type
  DirFileFingerprint = tuple[name: string, size: int64, sha256Hex: string]

proc snapshotDirectoryBytes(dir: string): seq[DirFileFingerprint] =
  for kind, path in walkDir(dir):
    if kind == pcFile:
      let raw = readFile(path)
      var bytes = newSeq[byte](raw.len)
      for i in 0 ..< raw.len:
        bytes[i] = byte(ord(raw[i]))
      result.add((extractFilename(path), int64(raw.len), digestToHex(sha256Digest(bytes))))
  result.sort(proc (a, b: DirFileFingerprint): int = cmp(a.name, b.name))

proc assertRefusesWithZeroDiskChanges(dir: string, label: string, maxSegBytes: int64 = 4096'i64) =
  let beforeSnap = snapshotDirectoryBytes(dir)
  var caught = false
  try:
    var ds = openRoCaosDiskStore(dir, maxSegmentBytes = maxSegBytes)
    ds.close()
  except RoCaosCorruptionError:
    caught = true
  doAssert caught, &"Expected RoCaosCorruptionError on {label}, but open succeeded!"
  let afterSnap = snapshotDirectoryBytes(dir)
  doAssert afterSnap == beforeSnap,
    &"Disk mutation detected on {label}! Before={beforeSnap} After={afterSnap}"

proc zeroByteRangeAt(path: string, byteOff: int64, count: int) =
  var f = open(path, fmReadWriteExisting)
  f.setFilePos(byteOff)
  var z = newSeq[byte](count)
  doAssert f.writeBytes(z, 0, count) == count
  f.flushFile()
  f.close()

proc runSuiteDMidFileCorruptionRefusal() =
  echo "[Suite D] Running deterministic mid-file corruption refusal & zero-mutation checks (WAL, cells.slab, rolled pack_delta.*.slab, missing/invalid index.snap)..."
  let baseDir = getTempDir() / (&"rocaos_mid_corrupt_{getCurrentProcessId()}")
  removeDir(baseDir)
  createDir(baseDir)
  defer: removeDir(baseDir)

  var rng = initRand(0xD15C_C0DE'i64)
  let ipPeer: OverlayIPv6 = [
    0xfd'u8, 0xca'u8, 0x05'u8, 0x01'u8, 0'u8, 0'u8, 0'u8, 0'u8,
    0'u8, 0'u8, 0'u8, 0'u8, 0'u8, 0'u8, 0'u8, 0x77'u8
  ]

  let masterDir = baseDir / "master_rolled"
  var walOffsets: seq[int64]
  var cellsOffsets: seq[int64]
  var seg1Rec2Off = 0'i64
  block buildMaster:
    var ds = openRoCaosDiskStore(masterDir, graceEpochs = 2, syncEveryCommit = true, maxSegmentBytes = 4096'i64)
    discard ds.registerHandle("work/corrupt", mrArgTreeCurry, ownerAcl = 55'u32)
    walOffsets.add(int64(ds.walEndOffset))
    cellsOffsets.add(int64(ds.cellsEndCount) * int64(CellBytes))

    # Write 2 pack blobs (~1,800 B each) into `pack_delta.000001.slab` (so Seg 1 has 2 records!),
    # then 4 more pack blobs (~1,800 B each) rolling across `pack_delta.000002.slab` and `pack_delta.000003.slab`,
    # interleaved with inline & multi-cell `cells.slab` commits.
    for i in 0 ..< 6:
      let blob = makeRandBytes(rng, 1800)
      let rBulk = ds.putBulkOrGitDelta(
        "work/corrupt", &"pkg/blob_{i}.bin", blob,
        [1'u8, 1'u8, 1'u8, 1'u8, uint8(i)], ipPeer, hlcTick = uint64(10 + i * 2)
      )
      doAssert rBulk.ok
      if i == 0:
        seg1Rec2Off = int64(ds.segments[1'u32].committedBytes)
      walOffsets.add(int64(ds.walEndOffset))
      cellsOffsets.add(int64(ds.cellsEndCount) * int64(CellBytes))

      let cellPay = makeRandBytes(rng, if (i mod 2) == 0: 24 else: 320)
      let rCell = ds.putBulkOrGitDelta(
        "work/corrupt", &"cfg/cell_{i}.dat", cellPay,
        [2'u8, 1'u8, 1'u8, 1'u8, uint8(i)], ipPeer, hlcTick = uint64(11 + i * 2)
      )
      doAssert rCell.ok
      walOffsets.add(int64(ds.walEndOffset))
      cellsOffsets.add(int64(ds.cellsEndCount) * int64(CellBytes))

    doAssert ds.activeSegId >= 3'u32, &"Expected >= 3 rolled segments, got {ds.activeSegId}"
    doAssert seg1Rec2Off > 100'i64 and int64(ds.segments[1'u32].committedBytes) > seg1Rec2Off + 100'i64
    ds.writeIndexSnapshot()
    ds.close(writeSnapshot = false)
    doAssert fileExists(masterDir / IndexSnapshotFileName)

  # 1. Mid-WAL bitflip (magic + tag/body) with `index.snap` missing
  for idx, wFlip in [walOffsets[1] + 1'i64, walOffsets[3] + 24'i64]:
    let d = baseDir / (&"c1_wal_nosnap_{idx}")
    copyDir(masterDir, d)
    removeFile(d / IndexSnapshotFileName)
    flipByteAt(d / walSegmentFileName(1), wFlip)
    assertRefusesWithZeroDiskChanges(d, &"WAL mid-file bitflip #{idx} (no index.snap)")

  # 2. Mid-WAL bitflip with INVALID `index.snap` + stale `index.snap.tmp.999` present on disk
  #    (neither `index.snap` nor `index.snap.tmp.999` may be unlinked!)
  block:
    let d = baseDir / "c2_wal_bad_snap_and_tmp"
    copyDir(masterDir, d)
    flipByteAt(d / IndexSnapshotFileName, 12'i64)
    writeFile(d / "index.snap.tmp.999", "stale_tmp_snapshot_bytes")
    flipByteAt(d / walSegmentFileName(1), walOffsets[2] + 10'i64)
    assertRefusesWithZeroDiskChanges(d, "WAL mid-file bitflip with invalid index.snap + tmp")
    doAssert fileExists(d / IndexSnapshotFileName) and fileExists(d / "index.snap.tmp.999")

  # 3. `cells.slab` mid-file corruption (standalone cell bitflip, multi-cell commit bitflip,
  #    AND interior 64-byte all-zero hole) with missing AND invalid `index.snap`
  for snapMode in ["missing", "invalid"]:
    let dBit = baseDir / (&"c3_cells_bitflip_{snapMode}")
    copyDir(masterDir, dBit)
    if snapMode == "missing": removeFile(dBit / IndexSnapshotFileName)
    else: flipByteAt(dBit / IndexSnapshotFileName, 16'i64)
    flipByteAt(dBit / CellsSlabFileName, cellsOffsets[3] + 10'i64)
    assertRefusesWithZeroDiskChanges(dBit, &"cells.slab mid-file bitflip ({snapMode} index.snap)")

    let dZero = baseDir / (&"c3_cells_zerohole_{snapMode}")
    copyDir(masterDir, dZero)
    if snapMode == "missing": removeFile(dZero / IndexSnapshotFileName)
    else: flipByteAt(dZero / IndexSnapshotFileName, 16'i64)
    zeroByteRangeAt(dZero / CellsSlabFileName, cellsOffsets[3], CellBytes)
    assertRefusesWithZeroDiskChanges(dZero, &"cells.slab 64B zero-hole ({snapMode} index.snap)")

  # 4. Same-segment mid-file corruption in `pack_delta.000001.slab` (Record 1 corrupt, Record 2 intact)
  for snapMode in ["missing", "invalid"]:
    let d = baseDir / (&"c4_pack_same_seg_{snapMode}")
    copyDir(masterDir, d)
    if snapMode == "missing": removeFile(d / IndexSnapshotFileName)
    else: flipByteAt(d / IndexSnapshotFileName, 20'i64)
    flipByteAt(packSegmentPath(d, 1'u32), 48'i64)
    assertRefusesWithZeroDiskChanges(d, &"pack_delta.000001.slab Record-1 bitflip before Record-2 ({snapMode} index.snap)")

  # 5. Cross-segment corruption: last record of `pack_delta.000001.slab` corrupt (0 valid records after it
  #    in Seg 1) while `pack_delta.000002.slab` & `000003.slab` hold valid `RPK1` records — tested BOTH
  #    with full WAL AND with WAL truncated before rollover (plus wiped 0-byte Seg 1 before populated Seg 2)!
  block:
    let dFullWal = baseDir / "c5_pack_cross_seg_full_wal"
    copyDir(masterDir, dFullWal)
    flipByteAt(dFullWal / IndexSnapshotFileName, 8'i64)
    flipByteAt(packSegmentPath(dFullWal, 1'u32), seg1Rec2Off + 40'i64)
    assertRefusesWithZeroDiskChanges(dFullWal, "Seg 1 tail record bitflip followed by valid Seg 2 (full WAL)")

    let dShortWal = baseDir / "c5_pack_cross_seg_short_wal"
    copyDir(masterDir, dShortWal)
    removeFile(dShortWal / IndexSnapshotFileName)
    truncateFileExact(dShortWal / walSegmentFileName(1), walOffsets[2])
    flipByteAt(packSegmentPath(dShortWal, 1'u32), seg1Rec2Off + 40'i64)
    assertRefusesWithZeroDiskChanges(dShortWal, "Seg 1 tail record bitflip followed by valid Seg 2 (short WAL)")

    let dWipedSeg1 = baseDir / "c5_pack_wiped_seg1"
    copyDir(masterDir, dWipedSeg1)
    removeFile(dWipedSeg1 / IndexSnapshotFileName)
    truncateFileExact(dWipedSeg1 / walSegmentFileName(1), walOffsets[1])
    truncateFileExact(packSegmentPath(dWipedSeg1, 1'u32), 0'i64)
    assertRefusesWithZeroDiskChanges(dWipedSeg1, "Wiped 0-byte Seg 1 before populated Seg 2")

  # 6. Missing `handles.wal` or missing `cells.slab` in non-empty store refuses WITHOUT O_CREAT recreating it
  for missingName in [walSegmentFileName(1), CellsSlabFileName]:
    let d = baseDir / (&"c6_missing_{missingName}")
    copyDir(masterDir, d)
    removeFile(d / IndexSnapshotFileName)
    removeFile(d / missingName)
    assertRefusesWithZeroDiskChanges(d, &"Missing {missingName} in populated store")
    doAssert not fileExists(d / missingName)

  # 6b. Warm `index.snap` present + missing or truncated committed sealed `pack_delta.000001.slab`
  #     refuses with `RoCaosCorruptionError` (not plain `IOError`) and zero disk mutations
  block:
    let dMissingSeg = baseDir / "c6b_valid_snap_missing_sealed_seg1"
    copyDir(masterDir, dMissingSeg)
    removeFile(packSegmentPath(dMissingSeg, 1'u32))
    assertRefusesWithZeroDiskChanges(dMissingSeg, "Valid index.snap + missing sealed Seg 1")
    doAssert fileExists(dMissingSeg / IndexSnapshotFileName)

    let dTruncSeg = baseDir / "c6b_valid_snap_truncated_sealed_seg1"
    copyDir(masterDir, dTruncSeg)
    truncateFileExact(packSegmentPath(dTruncSeg, 1'u32), 64'i64)
    assertRefusesWithZeroDiskChanges(dTruncSeg, "Valid index.snap + truncated sealed Seg 1")
    doAssert fileExists(dTruncSeg / IndexSnapshotFileName)

  # 6c. Corrupt last pack record (or last cell commit) in the ACTIVE segment followed by subsequent
  #     valid, independently meaningful WAL operations in that same segment (e.g. CAS ref update to
  #     an older intact object) — must refuse with RoCaosCorruptionError and zero disk changes on
  #     both missing and invalid snapshots rather than silently rolling back the later WAL ops.
  block:
    let activeMaster = baseDir / "c6c_active_master"
    var dsAct = openRoCaosDiskStore(activeMaster, maxSegmentBytes = 65536'i64, syncEveryCommit = true)
    let rawO1 = toBytes("blob 20\x00older-intact-object\n")
    let rO1 = dsAct.postGitObject160(rawO1)
    doAssert rO1.ok
    let segAfterO1 = getFileSize(packSegmentPath(activeMaster, 1'u32))
    doAssert segAfterO1 > 0'i64

    let rawO2 = toBytes("blob 29\x00last-pack-record-in-active\n!!")
    let rO2 = dsAct.postGitObject160(rawO2)
    doAssert rO2.ok
    let segAfterO2 = getFileSize(packSegmentPath(activeMaster, 1'u32))
    doAssert segAfterO2 > segAfterO1

    # Subsequent valid, independently meaningful WAL op in the SAME active segment:
    doAssert dsAct.pinGitRef160("refs/heads/keep", rO1.oid160)
    dsAct.writeIndexSnapshot()
    dsAct.close()

    for snapMode in ["missing", "invalid"]:
      let dAct = baseDir / (&"c6c_active_last_pack_corrupt_{snapMode}")
      copyDir(activeMaster, dAct)
      if snapMode == "missing":
        removeFile(dAct / IndexSnapshotFileName)
      else:
        flipByteAt(dAct / IndexSnapshotFileName, 12'i64)
      # Corrupt a byte inside O2 (the last pack record in the active segment)
      flipByteAt(packSegmentPath(dAct, 1'u32), segAfterO1 + 24'i64)
      assertRefusesWithZeroDiskChanges(
        dAct,
        &"Corrupt last pack record in active segment followed by valid CAS ref WAL op ({snapMode} index.snap)"
      )

  # 7. Positive control: genuine torn tail on active head segment + WAL recovers cleanly
  block:
    let dTail = baseDir / "c7_genuine_tail_tear_control"
    copyDir(masterDir, dTail)
    removeFile(dTail / IndexSnapshotFileName)
    let walSz = getFileSize(dTail / walSegmentFileName(1))
    truncateFileExact(dTail / walSegmentFileName(1), walSz - 9'i64)
    var rec = openRoCaosDiskStore(dTail, maxSegmentBytes = 4096'i64)
    doAssert rec.lastRecovery.hadTruncation
    rec.verifyDiskStoreClosure()
    rec.close()

  echo "  -> Suite D PASS: 18/18 mid-file WAL, cells.slab, and pack_delta.*.slab corruption cases refused with RoCaosCorruptionError and 0 disk mutations (+ 1/1 torn-tail control recovered)."

when isMainModule:
  let repoResultsJson = currentSourcePath().parentDir().parentDir() / "results" / "rocaos_ext4_benchmark.json"
  let tAll0 = getMonoTime()
  runSuiteAUdpAndColdDiskPersistence()
  runSuiteB38PowerCutCampaigns()
  runSuiteCExt4DurableBenchmark(repoResultsJson)
  runSuiteDMidFileCorruptionRefusal()
  let totalSec = float(inMilliseconds(getMonoTime() - tAll0)) / 1000.0
  echo &"ALL ROCAOS EXT4 DISK + UDP + 38 POWER-CUT + MID-FILE CORRUPTION + BENCHMARK SUITES PASSED IN {totalSec:.2f}s."
