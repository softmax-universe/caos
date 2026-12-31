## End-to-End Verification & `ext4` Benchmark Suite for:
##   1. FIPS 202 `SHAKE128`/`SHAKE256` & Zero-Bias Division-Free `16,384`-Bit `LtHash1024`,
##   2. `O(1)` Sub-Handle Mounts (`50,000` files), `O(1)` Mount Re-Prefixing, COW Isolation & 3-Way Merge,
##   3. Spliced SHA-256 & SHA-1 `checkpointWorkspaceTree` + `rocaos_reader` + `git index-pack --strict` / `fsck`,
##   4. WAL Power-Cut Tears, `RIS1` v5 `index.snap` `O(tail)` Reopen & Zero-Mutation Corruption Refusal,
##   5. 1-RTT `O(Delta)` Rateless IBLT Set Reconciliation (`10,000` entries, depth `8`, `>300B` paths, Byzantine checks).

import std/[algorithm, monotimes, os, osproc, strformat, strutils, tables, times]
import ../src/[rocaos_crypto, rocaos_iblt, rocaos_store, rocaos_disk, rocaos_reader]

proc bytesToHexLower(s: openArray[byte]): string =
  const H = "0123456789abcdef"
  result = newString(s.len * 2)
  for i, b in s:
    result[2 * i] = H[int(b) shr 4]
    result[2 * i + 1] = H[int(b) and 0xF]

proc strToBytes(s: string): seq[byte] =
  result = newSeq[byte](s.len)
  for i, ch in s:
    result[i] = byte(ord(ch))

proc dirSnapshotFingerprint(dir: string): Table[string, Digest256] =
  result = initTable[string, Digest256]()
  for kind, path in walkDir(dir):
    if kind == pcFile:
      let name = extractFilename(path)
      let content = readFile(path)
      result[name] = sha256String(content)

proc recomputeWalFrameTagInPlace(walBytes: var seq[byte], frameOffset: int) =
  doAssert frameOffset + 8 <= walBytes.len
  doAssert walBytes[frameOffset] == byte('R') and walBytes[frameOffset + 1] == byte('W') and
           walBytes[frameOffset + 2] == byte('L') and walBytes[frameOffset + 3] == byte('1')
  let bodyLen = (int(walBytes[frameOffset + 4]) shl 24) or
                (int(walBytes[frameOffset + 5]) shl 16) or
                (int(walBytes[frameOffset + 6]) shl 8) or
                int(walBytes[frameOffset + 7])
  let tagOff = frameOffset + 8 + bodyLen
  doAssert tagOff + 16 <= walBytes.len
  let d = sha256Digest(walBytes.toOpenArray(frameOffset, tagOff - 1))
  for i in 0 ..< 16:
    walBytes[tagOff + i] = d[i]

proc recomputeRis1SnapTagInPlace(snapBytes: var seq[byte]) =
  doAssert snapBytes.len > 24
  let tagOff = snapBytes.len - 16
  let d = sha256Digest(snapBytes.toOpenArray(0, tagOff - 1))
  for i in 0 ..< 16:
    snapBytes[tagOff + i] = d[i]

# ---------------------------------------------------------------------------
# 1. FIPS 202 `SHAKE128` / `SHAKE256` & `LtHash1024` Exact Zero-Bias Checks
# ---------------------------------------------------------------------------

proc testShakeAndLtHashPrimitives() =
  # Official NIST FIPS 202 vectors
  doAssert bytesToHexLower(shake128String("", 32)) ==
    "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26"
  doAssert bytesToHexLower(shake128String("abc", 32)) ==
    "5881092dd818bf5cf8a3ddb793fbcba74097d5c526a6d35f97b83351940f2cc8"
  doAssert digestToHex(shake256String("")) ==
    "46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f"

  # Multi-block (> 168B) chunked absorb & multi-block (> 512B) chunked squeeze equivalence
  var msg = newSeq[byte](611)
  for i in 0 ..< msg.len:
    msg[i] = byte((i * 73 + 19) and 0xFF)
  let oneShot = shake128(msg, 777)

  for stepSize in [1, 7, 64, 167, 168, 169, 300]:
    var st = initShake128()
    var off = 0
    while off < msg.len:
      let take = min(stepSize, msg.len - off)
      st.absorb(msg.toOpenArray(off, off + take - 1))
      off += take
    st.finalizeAbsorb()
    var outStream = newSeq[byte](777)
    var sOff = 0
    while sOff < outStream.len:
      let take = min(stepSize, outStream.len - sOff)
      st.squeeze(outStream.toOpenArray(sOff, sOff + take - 1))
      sOff += take
    doAssert outStream == oneShot

  # Exact zero-bias division-free reduction mod 65537 boundary checks
  doAssert reduceWord32Mod65537Exact(0x00000000'u32) == 0'u32
  doAssert reduceWord32Mod65537Exact(0x0000FFFF'u32) == 65535'u32
  doAssert reduceWord32Mod65537Exact(0x00010000'u32) == 65536'u32
  doAssert reduceWord32Mod65537Exact(0xFFFEFFFE'u32) == 0'u32
  doAssert reduceWord32Mod65537Exact(0xFFFEFFFF'u32) == 1'u32
  doAssert reduceWord32Mod65537Exact(0xFFFF0000'u32) == 2'u32
  doAssert reduceWord32Mod65537Exact(0xFFFFFFFE'u32) == 65536'u32
  for sample in [0'u32, 1'u32, 65535'u32, 65536'u32, 65537'u32, 65538'u32,
                 0x12345678'u32, 0x80000000'u32, 0xFFFEFFFE'u32, 0xFFFEFFFF'u32,
                 0xFFFF0000'u32, 0xFFFFFFFE'u32]:
    doAssert reduceWord32Mod65537Exact(sample) == (sample mod 65537'u32)

  # Lossless 2,176-byte serialization round-trip including residue 65536 + corruption rejection
  var h: LtHash1024
  for i in 0 ..< LtHashLanes:
    h.lanes[i] = uint32((i * 1031) mod 65537)
  h.lanes[0] = 65536'u32
  h.lanes[7] = 65536'u32
  h.lanes[513] = 65536'u32
  h.lanes[1023] = 65536'u32
  h.lanes[1] = 0'u32
  h.lanes[2] = 65535'u32

  let ser = serializeLtHash1024(h)
  doAssert ser.len == LtHashSerializedBytes
  var decH: LtHash1024
  doAssert deserializeLtHash1024(ser, decH)
  doAssert decH == h

  # Illegal residue > 65536 (bit16 == 1 with non-zero low16) MUST be rejected
  for badLane in [0, 1, 7, 513, 1023]:
    var corrupt = ser
    corrupt[2 * badLane] = 1'u8
    corrupt[2048 + (badLane shr 3)] = corrupt[2048 + (badLane shr 3)] or byte(1'u8 shl uint8(badLane and 7))
    var outBad: LtHash1024
    doAssert not deserializeLtHash1024(corrupt, outBad)

  var shortDummy: LtHash1024
  doAssert not deserializeLtHash1024(ser.toOpenArray(0, 2174), shortDummy)

  # Domain separation between leaf ("L"), mount ("M"), SHA-1 vs SHA-256, and empty step constant
  let d = sha256String("payload")
  let leaf256 = ltHashForLeaf(false, "100644", "pkg/mod", d)
  # Cross-check fast 64-bit lane squeeze against reference byte-stream squeezeU32LE across all 1,024 lanes
  block:
    var refSt = initShake128()
    refSt.absorbString("rocaos:lthash:v2:L:")
    refSt.absorbByte(0'u8)
    refSt.absorbString("100644")
    refSt.absorbByte(0'u8)
    refSt.absorbString("pkg/mod")
    refSt.absorbByte(0'u8)
    refSt.absorb(d)
    refSt.finalizeAbsorb()
    for laneIdx in 0 ..< LtHashLanes:
      var w = refSt.squeezeU32LE()
      while w == 0xFFFFFFFF'u32: w = refSt.squeezeU32LE()
      doAssert leaf256.lanes[laneIdx] == reduceWord32Mod65537Exact(w)
  let leafSha1 = ltHashForLeaf(true, "100644", "pkg/mod", d)
  let mnt256 = ltHashForMount(false, "pkg/mod", d)
  doAssert leaf256 != leafSha1
  doAssert leaf256 != mnt256
  doAssert ltHashStepId(ltHashZero()) == ltHashStepId(ltHashSub(leaf256, leaf256))
  echo "  [1/6] FIPS 202 SHAKE128/256 & zero-bias LtHash1024 checks passed."

# ---------------------------------------------------------------------------
# 2. Prefix Non-Shadowing, Hoist/Wrap Mount Moves, Cycle Rejection & GC Protection
# ---------------------------------------------------------------------------

proc testShadowingAndGcReachability(workRoot: string) =
  let dir = workRoot / "shadow_gc"
  removeDir(dir)
  createDir(dir)
  var ds = openRoCaosDiskStore(dir, graceEpochs = 2, syncEveryCommit = false)
  defer:
    if ds.isOpen: ds.close(writeSnapshot = false)
    removeDir(dir)

  let bA = ds.postGitObject256(gitObjectDigest("blob", strToBytes("blob-A")).rawObj)
  let bB = ds.postGitObject256(gitObjectDigest("blob", strToBytes("blob-B")).rawObj)
  let bUnref = ds.postGitObject256(gitObjectDigest("blob", strToBytes("blob-unref")).rawObj)
  doAssert bA.ok and bB.ok and bUnref.ok

  doAssert ds.createWorkspace("ws", false).status == wosOk
  doAssert ds.createWorkspace("ws", true).status == wosInvalidArg ## Namespace mismatch rejected
  doAssert ds.createWorkspace("ws", false).status == wosOk        ## Idempotent same namespace

  # Canonical path rejections
  for badPath in ["", "/lead", "trail/", "a//b", "./a", "a/../b", "a/.GiT/cfg", "a\0b"]:
    doAssert ds.putWorkspaceLeaf("ws", badPath, "100644", bA.oid256).status == wosInvalidArg

  # File-vs-directory non-shadowing
  doAssert ds.putWorkspaceLeaf("ws", "src/main.nim", "100644", bA.oid256).status == wosOk
  doAssert ds.putWorkspaceLeaf("ws", "src", "100644", bA.oid256).status == wosInvalidArg
  doAssert ds.putWorkspaceLeaf("ws", "src/main.nim/sub", "100644", bA.oid256).status == wosInvalidArg

  # Sub-handle mount non-shadowing & self-mount rejection
  doAssert ds.createWorkspace("sub", false).status == wosOk
  doAssert ds.putWorkspaceLeaf("sub", "data/train.bin", "100644", bB.oid256).status == wosOk

  doAssert ds.mountWorkspaceSubhandle("ws", "mnt", "ws").status == wosInvalidArg ## Self-mount rejected
  doAssert ds.mountWorkspaceSubhandle("ws", "src", "sub").status == wosInvalidArg ## Shadows src/main.nim
  doAssert ds.mountWorkspaceSubhandle("ws", "src/main.nim", "sub").status == wosInvalidArg
  doAssert ds.mountWorkspaceSubhandle("ws", "src/main.nim/inner", "sub").status == wosInvalidArg

  doAssert ds.mountWorkspaceSubhandle("ws", "deps/sub", "sub").status == wosOk
  doAssert ds.putWorkspaceLeaf("ws", "deps/sub/hijack.txt", "100644", bA.oid256).status == wosInvalidArg
  doAssert ds.putWorkspaceLeaf("ws", "deps", "100644", bA.oid256).status == wosInvalidArg
  doAssert ds.mountWorkspaceSubhandle("ws", "deps", "sub").status == wosInvalidArg

  # Hoist ("deps/sub" -> "deps") succeeds when "deps" has no other children, and wrap ("deps" -> "deps/sub") round-trips!
  let stepBeforeHoist = ds.getWorkspaceStepId("ws")
  doAssert ds.moveWorkspaceMount("ws", "deps/sub", "deps").status == wosOk
  doAssert ds.moveWorkspaceMount("ws", "deps", "deps/sub").status == wosOk
  doAssert ds.getWorkspaceStepId("ws") == stepBeforeHoist

  # Adding sibling "deps/other.txt" forbids hoisting "deps/sub" -> "deps"
  doAssert ds.putWorkspaceLeaf("ws", "deps/other.txt", "100644", bA.oid256).status == wosOk
  doAssert ds.moveWorkspaceMount("ws", "deps/sub", "deps").status == wosInvalidArg
  doAssert ds.deleteWorkspaceLeaf("ws", "deps/other.txt").status == wosOk

  # Even if "sub" workspace deletes its leaf, the mounted snapshot in "ws" protects `bB` across Stage-1 & Stage-2 GC!
  doAssert ds.deleteWorkspaceLeaf("sub", "data/train.bin").status == wosOk
  discard ds.sweepGcStage1Tombstone()
  for _ in 0 ..< 3: ds.advanceEpoch()
  discard ds.sweepGcStage2Reclaim()

  doAssert ds.probeGitObject256(bA.oid256) == gosLive
  doAssert ds.probeGitObject256(bB.oid256) == gosLive
  doAssert ds.probeGitObject256(bUnref.oid256) == gosReclaimed

  # Unmounting "deps/sub" allows Stage-1 + Stage-2 GC to reclaim `bB` and prune pinnedMountSnapshots
  doAssert ds.unmountWorkspaceSubhandle("ws", "deps/sub").status == wosOk
  discard ds.sweepGcStage1Tombstone()
  for _ in 0 ..< 3: ds.advanceEpoch()
  discard ds.sweepGcStage2Reclaim()
  doAssert ds.probeGitObject256(bB.oid256) == gosReclaimed
  doAssert ds.store.pinnedMountSnapshots.len == 0
  echo "  [2/6] Prefix non-shadowing, hoist/wrap moves, self-mount rejection & GC protection passed."

# ---------------------------------------------------------------------------
# 3. `50,000`-File Sub-Handle `O(1)` Mount/Move, COW Isolation, 3-Way Merge & Partial Verify
# ---------------------------------------------------------------------------

type MountBenchMetrics = object
  mount50kMemUs: float
  move50kMemUs: float
  mount50kWalUs: float
  move50kWalUs: float

proc test50kMountCowAnd3WayMerge(workRoot: string): MountBenchMetrics =
  let dir = workRoot / "mount_50k"
  removeDir(dir)
  createDir(dir)
  var ds = openRoCaosDiskStore(dir, syncEveryCommit = false)
  defer:
    if ds.isOpen: ds.close(writeSnapshot = false)
    removeDir(dir)

  var palette: array[32, Digest256]
  for i in 0 ..< palette.len:
    let r = ds.postGitObject256(gitObjectDigest("blob", strToBytes("dataset-chunk-" & $i)).rawObj)
    doAssert r.ok
    palette[i] = r.oid256

  # Build a 50,000-file sub-handle (`ds_50k`) in store.workspaces
  doAssert ds.createWorkspace("ds_50k", false).status == wosOk
  let dsWs = ds.store.workspaces["ds_50k"]
  for idx in 0 ..< 50_000:
    let s0 = idx div 1000
    let s1 = (idx div 50) mod 20
    let p = &"shard_{s0:02d}/batch_{s1:02d}/sample_{idx:05d}.tensor"
    let oid = palette[idx and 31]
    dsWs.state.leaves[p] = (mode: "100644", oid: oid)
    dsWs.state.addAncestorDirCounts(p)
    ltHashAddInPlace(dsWs.state.ltHash, ltHashForLeaf(false, "100644", p, oid))
  dsWs.state.stepIdValid = false
  let ds50kStep0 = ds.getWorkspaceStepId("ds_50k")

  doAssert ds.createWorkspace("exp_parent", false).status == wosOk
  doAssert ds.putWorkspaceLeaf("exp_parent", "config.json", "100644", palette[0]).status == wosOk
  let parentBeforeMount = ds.getWorkspaceStepId("exp_parent")

  # Benchmark in-memory O(1) mount & move across 200 iterations on the 50,000-file sub-handle
  doAssert ds.store.createWorkspace("bench_mem_parent", false).status == wosOk
  let tMountMem0 = getMonoTime()
  const MemIters = 200
  for _ in 0 ..< MemIters:
    let m = ds.store.mountWorkspaceSubhandle("bench_mem_parent", "inputs/dataset", "ds_50k")
    doAssert m.status == wosOk
    let u = ds.store.unmountWorkspaceSubhandle("bench_mem_parent", "inputs/dataset")
    doAssert u.status == wosOk
  let tMountMem1 = getMonoTime()
  result.mount50kMemUs = float(inNanoseconds(tMountMem1 - tMountMem0)) / (1000.0 * float(MemIters * 2))

  doAssert ds.store.mountWorkspaceSubhandle("bench_mem_parent", "inputs/dataset", "ds_50k").status == wosOk
  let tMoveMem0 = getMonoTime()
  for iter in 0 ..< MemIters:
    if (iter and 1) == 0:
      doAssert ds.store.moveWorkspaceMount("bench_mem_parent", "inputs/dataset", "cached/dataset").status == wosOk
    else:
      doAssert ds.store.moveWorkspaceMount("bench_mem_parent", "cached/dataset", "inputs/dataset").status == wosOk
  let tMoveMem1 = getMonoTime()
  result.move50kMemUs = float(inNanoseconds(tMoveMem1 - tMoveMem0)) / (1000.0 * float(MemIters))
  ds.store.workspaces.del("bench_mem_parent")

  # Benchmark WAL-journaled durable mount & move on ext4 (`ds`)
  let tMountWal0 = getMonoTime()
  let mr = ds.mountWorkspaceSubhandle("exp_parent", "inputs/dataset", "ds_50k")
  let tMountWal1 = getMonoTime()
  doAssert mr.status == wosOk and mr.childStepId == ds50kStep0
  result.mount50kWalUs = float(inNanoseconds(tMountWal1 - tMountWal0)) / 1000.0

  let parentAtInputs = ds.getWorkspaceStepId("exp_parent")
  doAssert parentAtInputs != parentBeforeMount

  let tMoveWal0 = getMonoTime()
  doAssert ds.moveWorkspaceMount("exp_parent", "inputs/dataset", "cached/dataset").status == wosOk
  let tMoveWal1 = getMonoTime()
  result.move50kWalUs = float(inNanoseconds(tMoveWal1 - tMoveWal0)) / 1000.0

  let parentAtCached = ds.getWorkspaceStepId("exp_parent")
  doAssert parentAtCached != parentAtInputs

  # COW Isolation: mutate `ds_50k` AFTER mount; `exp_parent` & pinned snapshot stay untouched!
  doAssert ds.putWorkspaceLeaf("ds_50k", "extra_new.tensor", "100644", palette[3]).status == wosOk
  doAssert ds.getWorkspaceStepId("ds_50k") != ds50kStep0
  doAssert ds.getWorkspaceStepId("exp_parent") == parentAtCached
  doAssert ds.store.pinnedMountSnapshots[ds50kStep0].leaves.len == 50_000
  doAssert "extra_new.tensor" notin ds.store.pinnedMountSnapshots[ds50kStep0].leaves

  # Move back to "inputs/dataset" -> exact telescopic cancellation (`thm-lthash-mount-move-cancel`)!
  doAssert ds.moveWorkspaceMount("exp_parent", "cached/dataset", "inputs/dataset").status == wosOk
  doAssert ds.getWorkspaceStepId("exp_parent") == parentAtInputs

  # O(1) 3-way disjoint merge commutativity + ring law + conflict rejection
  doAssert ds.createWorkspace("m_base", false).status == wosOk
  doAssert ds.putWorkspaceLeaf("m_base", "common/a.txt", "100644", palette[0]).status == wosOk
  doAssert ds.putWorkspaceLeaf("m_base", "common/del_by_a.txt", "100644", palette[1]).status == wosOk
  doAssert ds.mountWorkspaceSubhandle("m_base", "mnt/orig", "exp_parent").status == wosOk

  # Branch A: deletes common/del_by_a.txt, adds a_only/x.txt
  doAssert ds.mergeWorkspaces3Way("m_base", "m_base", "m_base", "m_branch_a").status == wosOk
  doAssert ds.deleteWorkspaceLeaf("m_branch_a", "common/del_by_a.txt").status == wosOk
  doAssert ds.putWorkspaceLeaf("m_branch_a", "a_only/x.txt", "100755", palette[4]).status == wosOk

  # Branch B: modifies common/a.txt, moves mount mnt/orig -> mnt/relocated
  doAssert ds.mergeWorkspaces3Way("m_base", "m_base", "m_base", "m_branch_b").status == wosOk
  doAssert ds.putWorkspaceLeaf("m_branch_b", "common/a.txt", "100644", palette[5]).status == wosOk
  doAssert ds.moveWorkspaceMount("m_branch_b", "mnt/orig", "mnt/relocated").status == wosOk

  let mAB = ds.mergeWorkspaces3Way("m_base", "m_branch_a", "m_branch_b", "m_out_ab")
  let mBA = ds.mergeWorkspaces3Way("m_base", "m_branch_b", "m_branch_a", "m_out_ba")
  doAssert mAB.status == wosOk and mBA.status == wosOk
  doAssert mAB.stepId == mBA.stepId
  let expectedRingLt = ltHashMerge3Way(
    ds.getWorkspaceLtHash("m_base"),
    ds.getWorkspaceLtHash("m_branch_a"),
    ds.getWorkspaceLtHash("m_branch_b")
  )
  doAssert ds.getWorkspaceLtHash("m_out_ab") == expectedRingLt

  # Regression (Finding 1): In-place 3-way merge where `dstId` aliases `branchAId`, `branchBId`, or `baseId`!
  doAssert ds.mergeWorkspaces3Way("m_base", "m_branch_a", "m_branch_a", "alias_a").status == wosOk
  doAssert ds.mergeWorkspaces3Way("m_base", "m_branch_b", "m_branch_b", "alias_b").status == wosOk
  doAssert ds.mergeWorkspaces3Way("m_base", "m_base", "m_base", "alias_base").status == wosOk
  let inPlaceA = ds.mergeWorkspaces3Way("m_base", "alias_a", "m_branch_b", "alias_a")
  doAssert inPlaceA.status == wosOk and inPlaceA.stepId == mAB.stepId
  let inPlaceB = ds.mergeWorkspaces3Way("m_base", "m_branch_a", "alias_b", "alias_b")
  doAssert inPlaceB.status == wosOk and inPlaceB.stepId == mAB.stepId
  let inPlaceBase = ds.mergeWorkspaces3Way("alias_base", "m_branch_a", "m_branch_b", "alias_base")
  doAssert inPlaceBase.status == wosOk and inPlaceBase.stepId == mAB.stepId

  # Regression (Finding 5 & 6): Invalid `childHintId` rejected & failed validation flushes ZERO dirty read touches to WAL
  discard ds.probeGitObject256(palette[0], countTouch = true)
  let walBeforeFailedOps = ds.walEndOffset
  doAssert ds.putWorkspaceLeaf("m_out_ab", "/illegal_leading_slash", "100644", palette[0]).status == wosInvalidArg
  doAssert ds.walEndOffset == walBeforeFailedOps
  var badHintErr: string
  let badHintDelta = WorkspaceBatchDelta(
    cloneFromWorkspaceId: "",
    putMounts: @[(prefix: "bad_hint_mnt", childStepId: ds50kStep0, childHintId: "bad\0hint")],
    expectedFinalStepId: ds.getWorkspaceStepId("m_out_ab")
  )
  doAssert ds.store.applyWorkspaceBatchDelta("m_out_ab", false, badHintDelta, badHintErr) == wosInvalidArg

  # Conflicting 3-way merge (both modify common/a.txt to different blobs) -> wosConflict
  doAssert ds.putWorkspaceLeaf("m_branch_a", "common/a.txt", "100644", palette[9]).status == wosOk
  doAssert ds.mergeWorkspaces3Way("m_base", "m_branch_a", "m_branch_b", "m_conflict").status == wosConflict
  doAssert "m_conflict" notin ds.store.workspaces

  # Mount-boundary partial verification (`verifyMountedSubhandleEntries`)
  doAssert ds.createWorkspace("partial_sub", false).status == wosOk
  for k in 0 ..< 256:
    doAssert ds.putWorkspaceLeaf("partial_sub", &"sub/item_{k:03d}.dat", "100644", palette[k and 31]).status == wosOk
  let pStep = ds.getWorkspaceStepId("partial_sub")
  var pEntries = workspaceSyncEntries(ds.store.workspaces["partial_sub"].state)
  doAssert verifyMountedSubhandleEntries(pStep, false, pEntries)
  pEntries[17].mode = "100755"
  doAssert not verifyMountedSubhandleEntries(pStep, false, pEntries)
  echo "  [3/6] 50,000-file O(1) mount/move, COW isolation, 3-way merge & mount-boundary verify passed."

# ---------------------------------------------------------------------------
# 4. Spliced `checkpointWorkspaceTree` (SHA-256 & SHA-1) + Reader + `git index-pack --strict` & `fsck`
# ---------------------------------------------------------------------------

proc verifyPackWithSystemGit(packBytes: seq[byte], rootHex: string, sha1: bool, repoDir: string,
                             expectedPaths: seq[string]) =
  removeDir(repoDir)
  createDir(repoDir)
  defer: removeDir(repoDir)
  let fmtFlag = if sha1: "--object-format=sha1" else: "--object-format=sha256"
  let (initOut, initRc) = execCmdEx(&"/usr/bin/git init --bare {fmtFlag} {quoteShell(repoDir)}")
  doAssert initRc == 0, initOut
  let packPath = repoDir / "objects" / "pack" / "pack-ws.pack"
  var packStr = newString(packBytes.len)
  for i, b in packBytes: packStr[i] = char(b)
  writeFile(packPath, packStr)
  let (idxOut, idxRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(repoDir)} index-pack --strict {quoteShell(packPath)}")
  doAssert idxRc == 0, "git index-pack --strict failed: " & idxOut
  let (fsckOut, fsckRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(repoDir)} fsck --full")
  doAssert fsckRc == 0, "git fsck --full failed: " & fsckOut
  let (lsOut, lsRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(repoDir)} ls-tree -r --name-only {rootHex}")
  doAssert lsRc == 0, "git ls-tree failed: " & lsOut
  var gotPaths: seq[string]
  for line in lsOut.splitLines():
    if line.len > 0: gotPaths.add(line)
  gotPaths.sort()
  var expSorted = expectedPaths
  expSorted.sort()
  doAssert gotPaths == expSorted, "Spliced Git tree paths mismatch: got " & $gotPaths & " vs " & $expSorted

proc testSplicedCheckpointAndGitFsck(workRoot: string) =
  let dir = workRoot / "ckpt_git"
  removeDir(dir)
  createDir(dir)
  var ds = openRoCaosDiskStore(dir, syncEveryCommit = true)
  defer:
    if ds.isOpen: ds.close(writeSnapshot = false)
    removeDir(dir)

  # --- SHA-256 nested 2-level mounted workspace ---
  let b256Root = ds.postGitObject256(gitObjectDigest("blob", strToBytes("# root readme\n")).rawObj)
  let b256Mid  = ds.postGitObject256(gitObjectDigest("blob", strToBytes("pub fn mid() {}\n")).rawObj)
  let b256Leaf = ds.postGitObject256(gitObjectDigest("blob", strToBytes("tensor_weights_v1")).rawObj)
  doAssert b256Root.ok and b256Mid.ok and b256Leaf.ok

  doAssert ds.createWorkspace("leaf256", false).status == wosOk
  doAssert ds.putWorkspaceLeaf("leaf256", "weights/w0.bin", "100644", b256Leaf.oid256).status == wosOk

  doAssert ds.createWorkspace("mid256", false).status == wosOk
  doAssert ds.putWorkspaceLeaf("mid256", "lib.rs", "100644", b256Mid.oid256).status == wosOk
  doAssert ds.mountWorkspaceSubhandle("mid256", "model", "leaf256").status == wosOk

  doAssert ds.createWorkspace("top256", false).status == wosOk
  doAssert ds.putWorkspaceLeaf("top256", "README.md", "100644", b256Root.oid256).status == wosOk
  doAssert ds.mountWorkspaceSubhandle("top256", "crates/engine", "mid256").status == wosOk
  doAssert ds.moveWorkspaceMount("top256", "crates/engine", "packages/engine").status == wosOk

  let ck256 = ds.checkpointWorkspaceTree("top256")
  doAssert ck256.ok

  # --- SHA-1 nested mounted workspace ---
  let b1Root = ds.postGitObject160(gitObjectKey("blob", strToBytes("sha1 root\n"), true).rawObj)
  let b1Sub  = ds.postGitObject160(gitObjectKey("blob", strToBytes("#!/bin/sh\necho ok\n"), true).rawObj)
  doAssert b1Root.ok and b1Sub.ok

  doAssert ds.createWorkspace("sub1", true).status == wosOk
  doAssert ds.putWorkspaceLeaf("sub1", "bin/run.sh", "100755", widenOid160(b1Sub.oid160)).status == wosOk

  doAssert ds.createWorkspace("top1", true).status == wosOk
  doAssert ds.putWorkspaceLeaf("top1", "Makefile", "100644", widenOid160(b1Root.oid160)).status == wosOk
  doAssert ds.mountWorkspaceSubhandle("top1", "tools/runner", "sub1").status == wosOk

  let ck1 = ds.checkpointWorkspaceTree("top1")
  doAssert ck1.ok and isSha1Key(ck1.root)

  # Verify via concurrent `RoCaosSnapshotReader`
  let reader = openSnapshotReader(ds)
  defer: reader.close()
  doAssert reader.headObject(ck256.root) == gosLive
  doAssert reader.headObject(ck1.root) == gosLive
  var rk: GitObjectKind
  var rawBytes: seq[byte]
  doAssert reader.readObject(ck256.root, rk, rawBytes) == (true, true) and rk == gokTree
  doAssert reader.readObject(ck1.root, rk, rawBytes) == (true, true) and rk == gokTree

  # Export `.pack` v2 and verify with `/usr/bin/git index-pack --strict` & `git fsck --full`
  let pack256 = ds.store.exportGitObjectsClosureAsPackV2([ck256.root])
  verifyPackWithSystemGit(
    pack256, digestToHex(ck256.root), false, workRoot / "git_verify_256",
    @["README.md", "packages/engine/lib.rs", "packages/engine/model/weights/w0.bin"]
  )

  let pack1 = ds.store.exportGitObjectsClosureAsPackV2Sha1([narrowOid160(ck1.root)])
  verifyPackWithSystemGit(
    pack1, oidHex(ck1.root), true, workRoot / "git_verify_sha1",
    @["Makefile", "tools/runner/bin/run.sh"]
  )
  echo "  [4/6] Spliced SHA-256 & SHA-1 checkpointWorkspaceTree + reader + git index-pack/fsck passed."

# ---------------------------------------------------------------------------
# 5. WAL Power-Cut Tears, `RIS1` v5 `index.snap` Reopen & Zero-Mutation Corruption Refusal
# ---------------------------------------------------------------------------

proc testWalTearsRis1V5AndCorruptionRefusal(workRoot: string) =
  let dir = workRoot / "crash_v5"
  removeDir(dir)
  createDir(dir)
  defer: removeDir(dir)

  var stepBeforeTear, stepFinal: Digest256
  var b1Oid, b2Oid: Digest256
  block:
    var ds = openRoCaosDiskStore(dir, syncEveryCommit = true)
    let b1 = ds.postGitObject256(gitObjectDigest("blob", strToBytes("durable-1")).rawObj)
    let b2 = ds.postGitObject256(gitObjectDigest("blob", strToBytes("durable-2")).rawObj)
    doAssert b1.ok and b2.ok
    b1Oid = b1.oid256
    b2Oid = b2.oid256
    doAssert ds.createWorkspace("child_snap", false).status == wosOk
    doAssert ds.putWorkspaceLeaf("child_snap", "inner/x.txt", "100644", b1Oid).status == wosOk
    doAssert ds.createWorkspace("main_ws", false).status == wosOk
    doAssert ds.mountWorkspaceSubhandle("main_ws", "vendor/child", "child_snap").status == wosOk
    ds.writeIndexSnapshot() ## Writes RIS1 v5 index.snap!
    # Post-snapshot tail WAL mutation
    doAssert ds.putWorkspaceLeaf("main_ws", "post_snap.txt", "100644", b2Oid).status == wosOk
    stepBeforeTear = ds.getWorkspaceStepId("main_ws")
    ds.close(writeSnapshot = false)

  # Verify RIS1 v5 snapshot + post-snapshot tail WAL replay
  block:
    var ds = openRoCaosDiskStore(dir, syncEveryCommit = true)
    doAssert ds.lastRecovery.usedIndexSnapshot
    doAssert ds.lastRecovery.walRecordsReplayed == 1
    doAssert ds.getWorkspaceStepId("main_ws") == stepBeforeTear
    ds.verifyDiskStoreClosure()
    ds.close(writeSnapshot = false)

  # Simulate power-cut torn trailing WAL frame (append partial RWL1 bytes) -> clean tail rollback
  block:
    let walPath = dir / "handles.000001.wal"
    var walRaw = strToBytes(readFile(walPath))
    let cleanLen = walRaw.len
    for b in [byte('R'), byte('W'), byte('L'), byte('1'), 0'u8, 0'u8, 0'u8, 40'u8, 16'u8, 0'u8]:
      walRaw.add(b)
    var s = newString(walRaw.len)
    for i, b in walRaw: s[i] = char(b)
    writeFile(walPath, s)

    var ds = openRoCaosDiskStore(dir, syncEveryCommit = true)
    doAssert ds.lastRecovery.hadTruncation
    doAssert ds.getWorkspaceStepId("main_ws") == stepBeforeTear
    doAssert getFileSize(walPath) == cleanLen
    ds.writeIndexSnapshot()
    stepFinal = ds.getWorkspaceStepId("main_ws")
    ds.close(writeSnapshot = false)

  # Tamper with `LtHash1024` inside `index.snap` (set illegal residue > 65536 and recompute RIS1 tag)
  # -> must reject malformed RIS1 v5 snapshot and fall back cleanly to byte-0 WAL replay!
  block:
    let snapPath = dir / "index.snap"
    var snapRaw = strToBytes(readFile(snapPath))
    # Locate the last 2176-byte LtHash1024 block before the 16-byte trailer tag and set lane 0 = 65537 (low16=1, bit16=1)
    let ltStart = snapRaw.len - 16 - LtHashSerializedBytes
    snapRaw[ltStart + 0] = 1'u8
    snapRaw[ltStart + 1] = 0'u8
    snapRaw[ltStart + 2048] = snapRaw[ltStart + 2048] or 0x01'u8
    recomputeRis1SnapTagInPlace(snapRaw)
    var s = newString(snapRaw.len)
    for i, b in snapRaw: s[i] = char(b)
    writeFile(snapPath, s)

    var ds = openRoCaosDiskStore(dir, syncEveryCommit = true)
    doAssert not ds.lastRecovery.usedIndexSnapshot
    doAssert ds.lastRecovery.snapshotFallbackUsed
    doAssert ds.getWorkspaceStepId("main_ws") == stepFinal
    ds.close(writeSnapshot = true)

  # Tamper with committed WAL frame (`walWorkspaceBatchApply` with forged expectedFinalStepId AND valid RWL1 tag!)
  # -> MUST refuse open with `RoCaosCorruptionError` and ZERO on-disk byte mutations!
  let corruptDir = workRoot / "corrupt_wal_zero_mut"
  removeDir(corruptDir)
  createDir(corruptDir)
  defer: removeDir(corruptDir)
  var batchFrameOff = 0
  block:
    var ds = openRoCaosDiskStore(corruptDir, syncEveryCommit = true)
    let b = ds.postGitObject256(gitObjectDigest("blob", strToBytes("payload")).rawObj)
    doAssert b.ok
    doAssert ds.createWorkspace("base", false).status == wosOk
    doAssert ds.createWorkspace("br_a", false).status == wosOk
    doAssert ds.putWorkspaceLeaf("br_a", "a.txt", "100644", b.oid256).status == wosOk
    doAssert ds.createWorkspace("br_b", false).status == wosOk
    batchFrameOff = int(ds.walEndOffset)
    doAssert ds.mergeWorkspaces3Way("base", "br_a", "br_b", "merged").status == wosOk
    ds.close(writeSnapshot = false)

  block:
    let walPath = corruptDir / "handles.000001.wal"
    var walRaw = strToBytes(readFile(walPath))
    # Flip 1 byte in `expectedFinalStepId` inside the tag-valid `walWorkspaceBatchApply` payload and re-sign RWL1 tag!
    let stepFieldPos = batchFrameOff + 8 + 24 + (2 + 6) + 1 + (2 + 4)
    walRaw[stepFieldPos] = walRaw[stepFieldPos] xor 0xFF'u8
    recomputeWalFrameTagInPlace(walRaw, batchFrameOff)
    var s = newString(walRaw.len)
    for i, b in walRaw: s[i] = char(b)
    writeFile(walPath, s)

    let beforeFp = dirSnapshotFingerprint(corruptDir)
    var raisedCorruption = false
    try:
      discard openRoCaosDiskStore(corruptDir, syncEveryCommit = true)
    except RoCaosCorruptionError:
      raisedCorruption = true
    doAssert raisedCorruption, "Expected RoCaosCorruptionError on tampered WAL LtHash1024 commitment!"
    let afterFp = dirSnapshotFingerprint(corruptDir)
    doAssert beforeFp == afterFp, "Tampered WAL refusal mutated on-disk bytes!"

  echo "  [5/6] WAL power-cut tears, RIS1 v5 reopen & zero-mutation corruption refusal passed."

# ---------------------------------------------------------------------------
# 6. 1-RTT Rateless IBLT (`10,000` Shared Entries at Depth 8, `Delta = 5` & `50`, `>300B` Paths,
#    Byzantine Poisoned-Sketch Refusal) & `ext4` Benchmarks
# ---------------------------------------------------------------------------

proc testRatelessIblt10kAndBenchmarks(workRoot: string, mountMetrics: MountBenchMetrics) =
  let dirA = workRoot / "iblt_peer_a"
  let dirB = workRoot / "iblt_peer_b"
  removeDir(dirA); createDir(dirA)
  removeDir(dirB); createDir(dirB)
  var dsA = openRoCaosDiskStore(dirA, syncEveryCommit = false)
  var dsB = openRoCaosDiskStore(dirB, syncEveryCommit = false)
  defer:
    if dsA.isOpen: dsA.close(writeSnapshot = false)
    if dsB.isOpen: dsB.close(writeSnapshot = false)
    removeDir(dirA)
    removeDir(dirB)

  # Benchmark 1: Single-gear SHAKE128 LtHash1024 vs Legacy 128-call SHA-256 SolidSisRing1024
  let sampleDigest = sha256String("bench-blob-oid")
  const HashBenchIters = 1000
  var sinkAcc = ltHashZero()
  let tLt0 = getMonoTime()
  for i in 0 ..< HashBenchIters:
    let h = ltHashForLeaf(false, "100644", "a/b/c/d/e/f/g/file_" & $i & ".rs", sampleDigest)
    ltHashAddInPlace(sinkAcc, h)
  let tLt1 = getMonoTime()
  let ltHashUsPerOp = float(inNanoseconds(tLt1 - tLt0)) / (1000.0 * float(HashBenchIters))
  doAssert sinkAcc.lanes[0] < LtHashModulus

  var legacySolid = initSolidSisRing1024(rmkFermat65537)
  let tSis0 = getMonoTime()
  for i in 0 ..< HashBenchIters:
    let diff = [RingDiffItem(key: "a/b/c/d/e/f/g/file_" & $i & ".rs", sign: 1, valueDigest: sampleDigest)]
    applyNetDiffsToSolid(legacySolid, diff)
  let tSis1 = getMonoTime()
  let legacySisUsPerOp = float(inNanoseconds(tSis1 - tSis0)) / (1000.0 * float(HashBenchIters))
  doAssert legacySolid.lanes[0] < PrimeFermat65537

  # Populate 64 shared blobs + 1 mounted sub-handle on both Peer A and Peer B
  var blobs: array[64, Digest256]
  for i in 0 ..< 64:
    let raw = gitObjectDigest("blob", strToBytes("shared-blob-payload-" & $i)).rawObj
    let rA = dsA.postGitObject256(raw)
    let rB = dsB.postGitObject256(raw)
    doAssert rA.ok and rB.ok and rA.oid256 == rB.oid256
    blobs[i] = rA.oid256

  for peer in [dsA, dsB]:
    doAssert peer.createWorkspace("shared_sub", false).status == wosOk
    doAssert peer.putWorkspaceLeaf("shared_sub", "sub/manifest.toml", "100644", blobs[63]).status == wosOk
    doAssert peer.createWorkspace("ws_10k", false).status == wosOk
    let ws = peer.store.workspaces["ws_10k"]
    # Build 10,000 depth-8 canonical entries identically on Peer A and Peer B
    for i in 0 ..< 9_999:
      let p = &"d1_{i and 7}/d2_{(i shr 3) and 7}/d3_{(i shr 6) and 7}/d4/d5/d6/d7/file_{i:05d}.dat"
      let oid = blobs[i and 63]
      ws.state.leaves[p] = (mode: "100644", oid: oid)
      ws.state.addAncestorDirCounts(p)
      ltHashAddInPlace(ws.state.ltHash, ltHashForLeaf(false, "100644", p, oid))
    ws.state.stepIdValid = false
    doAssert peer.mountWorkspaceSubhandle("ws_10k", "d1_mount/d2/d3/d4/d5/d6/d7/sub_v1", "shared_sub").status == wosOk

  doAssert dsA.getWorkspaceStepId("ws_10k") == dsB.getWorkspaceStepId("ws_10k")
  doAssert dsA.store.workspaces["ws_10k"].state.leaves.len + dsA.store.workspaces["ws_10k"].state.mounts.len == 10_000

  # --- Case A: Delta = 5 edits across 10,000 entries (including a >320-char path + mount move) ---
  let longPath = "d1_long/" & "very_deep_component_segment_0123456789/".repeat(8) & "leaf_tail.rs"
  doAssert longPath.len > 320
  doAssert dsB.putWorkspaceLeaf("ws_10k", longPath, "100755", blobs[11]).status == wosOk                  ## +1 add (multi-chunk)
  doAssert dsB.deleteWorkspaceLeaf("ws_10k", "d1_0/d2_0/d3_0/d4/d5/d6/d7/file_00000.dat").status == wosOk ## +1 del
  doAssert dsB.putWorkspaceLeaf("ws_10k", "d1_1/d2_0/d3_0/d4/d5/d6/d7/file_00001.dat", "100644", blobs[22]).status == wosOk ## +2 (-old +new)
  doAssert dsB.putWorkspaceLeaf("ws_10k", "d1_new/d2/d3/d4/d5/d6/d7/fresh.txt", "100644", blobs[33]).status == wosOk ## +1 add (total 5 ops = 6 diff entries, 8 symbols)

  let bucketsD5 = 32
  var wireD5: seq[byte]
  var errD5: string
  let tD5_0 = getMonoTime()
  doAssert dsB.encodeWorkspaceRatelessIblt("ws_10k", bucketsD5, wireD5, errD5) == wosOk
  let recD5Dry = dsA.reconcileWorkspaceRatelessIblt("ws_10k", wireD5, applyToLocal = false)
  let tD5_1 = getMonoTime()
  doAssert recD5Dry.status == wosOk, recD5Dry.err
  doAssert recD5Dry.addedCount == 3 and recD5Dry.removedCount == 2
  let d5TotalMs = float(inNanoseconds(tD5_1 - tD5_0)) / 1_000_000.0

  # Byzantine poisoned-sketch checks BEFORE applying to `dsA`:
  let stepABeforePoison = dsA.getWorkspaceStepId("ws_10k")
  let walABeforePoison = dsA.walEndOffset
  # (a) Tamper with senderStepId in wire header and re-sign RIB1 SHA-256 transport tag
  var poisonedWire = wireD5
  poisonedWire[12] = poisonedWire[12] xor 0x5A'u8
  let pEnd = poisonedWire.len - 16
  let newTag = sha256Digest(poisonedWire.toOpenArray(0, pEnd - 1))
  for i in 0 ..< 16: poisonedWire[pEnd + i] = newTag[i]
  let badRec = dsA.reconcileWorkspaceRatelessIblt("ws_10k", poisonedWire, applyToLocal = true)
  doAssert badRec.status == wosCorruption
  doAssert dsA.getWorkspaceStepId("ws_10k") == stepABeforePoison
  doAssert dsA.walEndOffset == walABeforePoison

  # (b) Apply genuine Delta = 5 sketch to `dsA` -> exact stepId match!
  let appD5 = dsA.reconcileWorkspaceRatelessIblt("ws_10k", wireD5, applyToLocal = true)
  doAssert appD5.status == wosOk
  doAssert dsA.getWorkspaceStepId("ws_10k") == dsB.getWorkspaceStepId("ws_10k")

  # --- Case B: Delta = 50 net entry differences across 10,000 entries ---
  # Apply 25 additions + 25 deletions on Peer B (= 50 symmetric-difference entries)
  for k in 0 ..< 25:
    let addP = &"d1_batch50/d2/d3/d4/d5/d6/d7/added_{k:03d}.dat"
    doAssert dsB.putWorkspaceLeaf("ws_10k", addP, "100644", blobs[(k * 3) and 63]).status == wosOk
    let idx = 100 + k
    let delP = &"d1_{idx and 7}/d2_{(idx shr 3) and 7}/d3_{(idx shr 6) and 7}/d4/d5/d6/d7/file_{idx:05d}.dat"
    doAssert dsB.deleteWorkspaceLeaf("ws_10k", delP).status == wosOk

  let bucketsD50 = 128
  var wireD50: seq[byte]
  var errD50: string
  let tD50_0 = getMonoTime()
  doAssert dsB.encodeWorkspaceRatelessIblt("ws_10k", bucketsD50, wireD50, errD50) == wosOk
  let appD50 = dsA.reconcileWorkspaceRatelessIblt("ws_10k", wireD50, applyToLocal = true)
  let tD50_1 = getMonoTime()
  doAssert appD50.status == wosOk, appD50.err
  doAssert appD50.addedCount == 25 and appD50.removedCount == 25
  doAssert dsA.getWorkspaceStepId("ws_10k") == dsB.getWorkspaceStepId("ws_10k")
  let d50TotalMs = float(inNanoseconds(tD50_1 - tD50_0)) / 1_000_000.0

  # Verify P2 closure refusal when remote sketch references an unstored blob (and zero dirty-touch WAL flush!)
  let unstored = dsB.postGitObject256(gitObjectDigest("blob", strToBytes("only-on-peer-B")).rawObj)
  doAssert unstored.ok
  doAssert dsB.putWorkspaceLeaf("ws_10k", "only_b.txt", "100644", unstored.oid256).status == wosOk
  var wireMissingBlob: seq[byte]
  doAssert dsB.encodeWorkspaceRatelessIblt("ws_10k", 16, wireMissingBlob, errD50) == wosOk
  let stepABeforeClosure = dsA.getWorkspaceStepId("ws_10k")
  discard dsA.probeGitObject256(blobs[0], countTouch = true)
  let walABeforeClosure = dsA.walEndOffset
  doAssert dsA.reconcileWorkspaceRatelessIblt("ws_10k", wireMissingBlob, applyToLocal = false).status == wosOk
  doAssert dsA.reconcileWorkspaceRatelessIblt("ws_10k", wireMissingBlob, applyToLocal = true).status == wosClosure
  doAssert dsA.getWorkspaceStepId("ws_10k") == stepABeforeClosure
  doAssert dsA.walEndOffset == walABeforeClosure

  # Regression (Finding 2 & 7): Wrapping int32 (`low(int32)` / `high(int32)`) wire bucket counts & out-of-position forged singletons
  block:
    for extremeCount in [low(int32), high(int32)]:
      var extremeBuckets = encodeRatelessSketch(@[], 8)
      extremeBuckets[0].count = extremeCount
      let extremeWire = serializeRatelessSketch(extremeBuckets, stepABeforeClosure)
      let extRes = dsA.reconcileWorkspaceRatelessIblt("ws_10k", extremeWire, applyToLocal = true)
      doAssert extRes.status in {wosConflict, wosCorruption}
      doAssert dsA.getWorkspaceStepId("ws_10k") == stepABeforeClosure

    # Craft an out-of-position singleton in bucket `bIdx >= 1` that `sym`'s own bucket stream does NOT hit
    let fakeEntry = WorkspaceSyncEntry(
      kind: wsekLeaf, sha1Namespace: false, mode: "100644",
      path: "forged/out_of_pos.txt", targetId: blobs[0]
    )
    var fakeSyms: seq[RibltSymbol214]
    doAssert splitEntryIntoSymbols(fakeEntry, fakeSyms) and fakeSyms.len == 1
    let fSym = fakeSyms[0]
    let fChk = computeSymbolChecksum128(fSym)
    var fStream = initSymbolBucketStream(fSym)
    var hitSet: seq[int]
    var nxt = fStream.nextBucketIndex()
    while nxt < 16:
      hitSet.add(nxt)
      nxt = fStream.nextBucketIndex()
    var unvisitedBucket = -1
    for cand in 1 ..< 16:
      if cand notin hitSet:
        unvisitedBucket = cand
        break
    doAssert unvisitedBucket >= 1
    var forgedBuckets = newSeq[RatelessIbltBucket](16)
    forgedBuckets[unvisitedBucket] = RatelessIbltBucket(count: 1'i32, checksum128: fChk, symbolXor: fSym)
    doAssert reconcileRatelessSketch(@[], ltHashZero(), false, forgedBuckets, ltHashStepId(ltHashZero())).status == rsCorruptSketch
    var sDec = initRatelessDecoder(@[], ltHashZero(), false, ltHashStepId(ltHashZero()))
    for fb in forgedBuckets:
      sDec.ingestRemoteBucket(fb)
    doAssert sDec.finalizeReconcile().status == rsCorruptSketch

  # Regression (Finding 3): Hierarchical bottom-up 2-store cross-peer Rateless IBLT sync (`sub` -> `main` + checkpoint + WAL/RIS1 v5 reopen)
  block:
    let hDirA = workRoot / "hier_iblt_a"
    let hDirB = workRoot / "hier_iblt_b"
    removeDir(hDirA); createDir(hDirA)
    removeDir(hDirB); createDir(hDirB)
    defer:
      removeDir(hDirA)
      removeDir(hDirB)
    var hA = openRoCaosDiskStore(hDirA, syncEveryCommit = true)
    var hB = openRoCaosDiskStore(hDirB, syncEveryCommit = true)
    let rawSub = gitObjectDigest("blob", strToBytes("sub-dataset-v2")).rawObj
    let rawTop = gitObjectDigest("blob", strToBytes("parent-entrypoint")).rawObj
    let pSubA = hA.postGitObject256(rawSub); let pTopA = hA.postGitObject256(rawTop)
    let pSubB = hB.postGitObject256(rawSub); let pTopB = hB.postGitObject256(rawTop)
    doAssert pSubA.ok and pTopA.ok and pSubB.ok and pTopB.ok

    # Peer B builds `sub_ws` and mounts it into `main_ws`
    doAssert hB.createWorkspace("sub_ws", false).status == wosOk
    doAssert hB.putWorkspaceLeaf("sub_ws", "weights/layer0.bin", "100644", pSubB.oid256).status == wosOk
    doAssert hB.createWorkspace("main_ws", false).status == wosOk
    doAssert hB.putWorkspaceLeaf("main_ws", "train.py", "100755", pTopB.oid256).status == wosOk
    doAssert hB.mountWorkspaceSubhandle("main_ws", "mounted/sub", "sub_ws").status == wosOk
    let ckB = hB.checkpointWorkspaceTree("main_ws")
    doAssert ckB.ok

    # Peer A starts with empty `sub_ws` and `main_ws` (never calling `mountWorkspaceSubhandle` directly!)
    doAssert hA.createWorkspace("sub_ws", false).status == wosOk
    doAssert hA.createWorkspace("main_ws", false).status == wosOk
    var subSketch, mainSketch: seq[byte]
    var sErr: string
    doAssert hB.encodeWorkspaceRatelessIblt("sub_ws", 16, subSketch, sErr) == wosOk
    doAssert hB.encodeWorkspaceRatelessIblt("main_ws", 16, mainSketch, sErr) == wosOk

    # Syncing `main_ws` BEFORE `sub_ws` must fail P2 closure cleanly; syncing `sub_ws` THEN `main_ws` succeeds!
    doAssert hA.reconcileWorkspaceRatelessIblt("main_ws", mainSketch, applyToLocal = true).status == wosClosure
    doAssert hA.reconcileWorkspaceRatelessIblt("sub_ws", subSketch, applyToLocal = true).status == wosOk
    let syncMain = hA.reconcileWorkspaceRatelessIblt("main_ws", mainSketch, applyToLocal = true)
    doAssert syncMain.status == wosOk, syncMain.err
    doAssert hA.getWorkspaceStepId("main_ws") == hB.getWorkspaceStepId("main_ws")
    let ckA = hA.checkpointWorkspaceTree("main_ws")
    doAssert ckA.ok and ckA.root == ckB.root
    let expectedMainStep = hA.getWorkspaceStepId("main_ws")
    hB.close(writeSnapshot = false)
    hA.close(writeSnapshot = true)

    # Reopen Peer A via RIS1 v5 index.snap AND via byte-0 WAL replay
    var hASnap = openRoCaosDiskStore(hDirA, syncEveryCommit = true)
    doAssert hASnap.lastRecovery.usedIndexSnapshot
    doAssert hASnap.getWorkspaceStepId("main_ws") == expectedMainStep
    doAssert hASnap.checkpointWorkspaceTree("main_ws").root == ckB.root
    hASnap.close(writeSnapshot = false)

    removeFile(hDirA / "index.snap")
    var hAWal = openRoCaosDiskStore(hDirA, syncEveryCommit = true)
    doAssert not hAWal.lastRecovery.usedIndexSnapshot
    doAssert hAWal.getWorkspaceStepId("main_ws") == expectedMainStep
    doAssert hAWal.checkpointWorkspaceTree("main_ws").root == ckB.root
    hAWal.close(writeSnapshot = false)

  echo "  [6/6] 1-RTT Rateless IBLT (10,000 entries, depth 8, >320B path, Byzantine & P2 refusal) passed."
  echo ""
  echo "=== RoCAOS LtHash1024 + O(1) Sub-Handle Mounts + Rateless IBLT Benchmarks (ext4) ==="
  echo &"  1. Per-edit 1,024-lane hash expansion:"
  echo &"     - Single-gear SHAKE128 LtHash1024:      {ltHashUsPerOp:7.2f} us/op"
  echo &"     - Legacy 128x SHA-256 SolidSisRing1024: {legacySisUsPerOp:7.2f} us/op  ({legacySisUsPerOp / max(0.001, ltHashUsPerOp):.2f}x speedup)"
  echo &"  2. 50,000-file sub-handle O(1) mount & re-prefix move:"
  echo &"     - In-memory O(1) mount/unmount:         {mountMetrics.mount50kMemUs:7.2f} us/op"
  echo &"     - In-memory O(1) moveWorkspaceMount:    {mountMetrics.move50kMemUs:7.2f} us/op"
  echo &"     - Durable WAL mount (ext4):             {mountMetrics.mount50kWalUs:7.2f} us/op"
  echo &"     - Durable WAL moveWorkspaceMount(ext4): {mountMetrics.move50kWalUs:7.2f} us/op"
  echo &"  3. 1-RTT Rateless IBLT across 10,000 depth-8 entries (encode + peel + LtHash1024 verify):"
  echo &"     - Delta =  5 edits ({bucketsD5:3d} buckets): wire = {wireD5.len:6d} B, end-to-end = {d5TotalMs:6.2f} ms"
  echo &"     - Delta = 50 edits ({bucketsD50:3d} buckets): wire = {wireD50.len:6d} B, end-to-end = {d50TotalMs:6.2f} ms"

proc runAll() =
  echo "[test_rocaos_lthash_mounts] Running SHAKE128/LtHash1024 + Sub-Handle Mounts + Rateless IBLT suite..."
  let workRoot = getTempDir() / ("rocaos_lthash_mounts_" & $getCurrentProcessId())
  removeDir(workRoot)
  createDir(workRoot)
  defer: removeDir(workRoot)

  testShakeAndLtHashPrimitives()
  testShadowingAndGcReachability(workRoot)
  let mountMetrics = test50kMountCowAnd3WayMerge(workRoot)
  testSplicedCheckpointAndGitFsck(workRoot)
  testWalTearsRis1V5AndCorruptionRefusal(workRoot)
  testRatelessIblt10kAndBenchmarks(workRoot, mountMetrics)
  echo "[test_rocaos_lthash_mounts] ALL TESTS PASSED."

when isMainModule:
  runAll()
