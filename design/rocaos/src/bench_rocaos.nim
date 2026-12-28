## RoCAOS Deconfounded Microbenchmark & 1,000-Write `caosd-prod`-Shaped Replay Benchmark
## Using Standard Git Pack-Deltas (`gitformat-pack(5)` `COPY`/`INSERT`), Zero Custom Chunking.
##
## Compares:
##   1. `RoCAOS + Standard Git Pack-Deltas` (`P = 83`, Zero-Padding `K x 64 B` packets, inline
##      body-less `<= 32 B` commits, single-packet `uvDeltaPut` Git `OBJ_REF_DELTA` edits to large
##      files, CAOS-owned immutable pack-delta slab, `~18.6 ns` ArgTree currying, Two-Gear `SIS`)
##   2. `Incremental LooseGitTreeStore` (CAOS's current `loose-object-store.md` baseline: whole
##      loose blobs + nested canonical Git `tree` wrappers, hashing only dirty spine per write)
##   3. `Fixed1280PaddedPackets` (wire control: padding every packet flush out to `1,280 B`)

import std/[algorithm, json, monotimes, os, random, sets, strformat, strutils, tables, times]
import ./[rocaos_crypto, rocaos_git_delta, rocaos_cell, rocaos_store]

proc makeBytes(rng: var Rand, n: int): seq[byte] =
  result = newSeq[byte](n)
  for i in 0 ..< n:
    result[i] = byte(rng.rand(0 .. 255))

proc nsPerOp(start, stop: MonoTime, iters: int): float =
  float(inNanoseconds(stop - start)) / float(max(1, iters))

proc main() =
  var rng = initRand(0x20261227'i64)
  let ipSrc = deriveOverlayIpv6([byte 1, 2, 3, 4, 5, 6, 7, 8])
  let ipDst = deriveOverlayIpv6([byte 9, 10, 11, 12, 13, 14, 15, 16])
  let samplePath: ArgTreeCoords5 = [4'u8, 12'u8, 7'u8, 33'u8, 19'u8]

  # -------------------------------------------------------------------------
  # Part A: Primitive Latency Microbenchmarks
  # -------------------------------------------------------------------------
  const MicroIters = 100_000
  let sampleBody24 = makeBytes(rng, 24)
  let sampleCell50 = makeArgTreeInlineCell(uvPut, 42'u32, sampleBody24, samplePath)
  let sampleHead0  = makeHeadCell(uvPut, 42'u32, 6, 288'u16, sampleBody24, ipSrc, samplePath)

  var sinkCell = sampleCell50
  let tCurry0 = getMonoTime()
  for i in 0 ..< MicroIters:
    sinkCell = curryCellArgPath(sinkCell, i mod 5, 1)
  let tCurry1 = getMonoTime()
  let curryNs = nsPerOp(tCurry0, tCurry1, MicroIters)

  var sinkHead = sampleHead0
  let tRehome0 = getMonoTime()
  for i in 0 ..< MicroIters:
    sinkHead = rehomeCellIpv6(sinkHead, ipDst, uint8(i and 31))
  let tRehome1 = getMonoTime()
  let rehomeNs = nsPerOp(tRehome0, tRehome1, MicroIters)

  var sinkValid = 0
  let tInspect0 = getMonoTime()
  for i in 0 ..< (MicroIters div 2):
    let inf = inspectCell(sinkCell)
    if inf.integrityOk: inc sinkValid
  let tInspect1 = getMonoTime()
  let inspectInlineNs = nsPerOp(tInspect0, tInspect1, MicroIters div 2)

  let mPre = sl2FromToken("(fn")
  let mOld = sl2FromToken("old_expr)")
  let mNew = sl2FromToken("new_expr)")
  var curWhole = sl2Mul(sl2Mul(mPre, mOld), sl2FromToken("tail)"))
  let tSplice0 = getMonoTime()
  for i in 0 ..< MicroIters:
    if (i and 1) == 0:
      curWhole = sl2SpliceSubexpr(curWhole, mPre, mOld, mNew)
    else:
      curWhole = sl2SpliceSubexpr(curWhole, mPre, mNew, mOld)
  let tSplice1 = getMonoTime()
  doAssert sl2Determinant(curWhole) == 1'u64 and sinkValid > 0
  let sl2SpliceNs = nsPerOp(tSplice0, tSplice1, MicroIters)

  # -------------------------------------------------------------------------
  # Part B: 1,000-Write `caosd-prod`-Shaped Nested Working-Set Replay
  #   Models an active 64-file nested repository (depth 5) undergoing 1,000 writes:
  #     - 35% hot scratch / step-counter overwrites across 6 scratch slots (`<= 24 B` inline)
  #     - 25% ArgTree scalar / config / flag updates (`<= 28 B` inline -> 1 cell, 0 external blob!)
  #     - 30% medium code/note updates (`64 .. 640 B` around `caosd-prod` `294 B` median)
  #     - 10% localized 9-byte edits to 8 bulk files (`4,096 .. 8,192 B` -> Git `OBJ_REF_DELTA`!)
  #   Plus 10 `ArgTree` curry overlays and periodic epoch seals (`every 100 writes`).
  # -------------------------------------------------------------------------
  const TotalWrites = 1000
  const SealInterval = 100
  const InteractiveFlushEvery = 4

  type ReplayOp = object
    path: string
    coords: ArgTreeCoords5
    payload: seq[byte]
    isLargeBulkSlot: bool
    flushAfter: bool

  var largeFiles = newSeq[seq[byte]](8)
  for k in 0 ..< 8:
    largeFiles[k] = makeBytes(rng, 4096 + (k mod 4) * 1024)
  var largeSlotInitialized: array[8, bool]

  var ops = newSeq[ReplayOp](TotalWrites)
  let dirsL0 = ["agents", "models", "runs", "evals"]
  let dirsL1 = ["cfg", "ckpt_meta", "prompts", "metrics"]
  for idx in 0 ..< TotalWrites:
    let u = rng.rand(0 .. 99)
    if u < 35:
      let slot = idx mod 6
      let path = &"runs/hot_scratch/step_{slot}.counter"
      let coords = foldDeepArgTreePath([3, 1, 1, 1, slot])
      ops[idx] = ReplayOp(
        path: path,
        coords: coords,
        payload: makeBytes(rng, rng.rand(8 .. 24)),
        flushAfter: ((idx + 1) mod InteractiveFlushEvery == 0)
      )
    elif u < 60:
      let slot = idx mod 24
      let l0 = slot mod 4; let l1 = (slot div 4) mod 4
      let path = &"{dirsL0[l0]}/{dirsL1[l1]}/sub_{slot mod 3}/lvl_1/arg_{slot}.scalar"
      let coords = foldDeepArgTreePath([l0 + 1, l1 + 1, (slot mod 3) + 1, 1, slot])
      ops[idx] = ReplayOp(
        path: path,
        coords: coords,
        payload: makeBytes(rng, rng.rand(6 .. 28)),
        flushAfter: ((idx + 1) mod InteractiveFlushEvery == 0)
      )
    elif u < 90:
      let slot = idx mod 26
      let l0 = slot mod 4; let l1 = (slot div 4) mod 4
      let path = &"{dirsL0[l0]}/{dirsL1[l1]}/sub_{slot mod 3}/lvl_2/blob_{slot}.dat"
      let coords = foldDeepArgTreePath([l0 + 1, l1 + 1, (slot mod 3) + 1, 2, slot])
      ops[idx] = ReplayOp(
        path: path,
        coords: coords,
        payload: makeBytes(rng, rng.rand(64 .. 640)),
        flushAfter: ((idx + 1) mod InteractiveFlushEvery == 0)
      )
    else:
      let slot = idx mod 8
      var nextBuf: seq[byte]
      if not largeSlotInitialized[slot]:
        largeSlotInitialized[slot] = true
        nextBuf = largeFiles[slot]
      else:
        let cur = largeFiles[slot]
        let insPos = min(cur.len - 1, 96 + ((idx * 173) mod max(1, cur.len - 128)))
        nextBuf = newSeq[byte](cur.len + 9)
        for k in 0 ..< insPos: nextBuf[k] = cur[k]
        for k in 0 ..< 9: nextBuf[insPos + k] = byte(rng.rand(0 .. 255))
        for k in insPos ..< cur.len: nextBuf[k + 9] = cur[k]
        largeFiles[slot] = nextBuf
      let l0 = slot mod 4; let l1 = (slot div 4) mod 4
      let path = &"{dirsL0[l0]}/{dirsL1[l1]}/sub_bulk/lvl_3/trace_{slot}.bin"
      let coords = foldDeepArgTreePath([l0 + 1, l1 + 1, 7, 3, slot])
      ops[idx] = ReplayOp(
        path: path,
        coords: coords,
        payload: nextBuf,
        isLargeBulkSlot: true,
        flushAfter: ((idx + 1) mod InteractiveFlushEvery == 0)
      )

  # --- Arm 1: RoCAOS + Standard Git Pack-Deltas (`P = 83`, `K x 64 B`, `OBJ_REF_DELTA`) ---
  let store = newRoCaosStore(graceEpochs = 2, ringKind = rmkCunningham65521)
  discard store.registerHandle("main/work", mrArgTreeCurry, ownerAcl = 1001'u32)
  discard store.registerHandle("overlay/patch", mrArgTreeCurry, ownerAcl = 1001'u32)

  for k in 0 ..< 12:
    let sc = makeArgTreeInlineCell(uvCurry, 1001'u32, makeBytes(rng, 18),
                                   [1'u8, uint8(k + 1), 0'u8, 0'u8, 0'u8])
    let cm = scanAndUnpackCells([sc]).commits[0]
    discard store.applyCommitToHandle("overlay/patch", cm, path = &"flag_{k}.arg", hlcTick = uint64(k + 1))

  var pb = initPacketBuilder(ipSrc, ipDst)
  var inlineBodylessCommits = 0
  var singlePacketRawCommits = 0
  var singlePacketGitDeltaCommits = 0
  var bulkBaseSlabCommits = 0
  var totalLiquidSignedOps = 0
  var totalNetSisDiffsExpanded = 0
  var sisSealAccumUs = 0'i64

  let tRo0 = getMonoTime()
  for idx, op in ops:
    let hadPrev = op.path in store.handles["main/work"].entries
    let ar = store.putBulkOrGitDeltaToHandle(
      handleId = "main/work",
      path = op.path,
      fullPayload = op.payload,
      argCoords = op.coords,
      dstIpv6 = ipDst,
      hlcTick = uint64(idx + 100),
      preferArgTreeInline = (op.payload.len <= MaxArgTreeInlineBytes)
    )
    doAssert ar.ok
    totalLiquidSignedOps += (if hadPrev: 2 else: 1)

    if ar.usedGitDelta:
      inc singlePacketGitDeltaCommits
    elif op.payload.len > MaxSinglePacketPayloadBytes:
      inc bulkBaseSlabCommits
    elif ar.wireCells.len == 1:
      inc inlineBodylessCommits
    else:
      inc singlePacketRawCommits

    pb.pushCommitCells(ar.wireCells)
    if op.flushAfter:
      pb.flushOpenPacket()

    if (idx + 1) mod SealInterval == 0:
      let branchId = "branch/curried_" & $((idx + 1) div SealInterval)
      discard store.curryArgTreeHandles(branchId, "main/work", "overlay/patch",
                                        mountPrefix = "curried_flags", mountLevel = 0, shiftOffset = 5)
      let tSeal0 = getMonoTime()
      let (_, netDiffs) = store.sealHandle("main/work")
      let tSeal1 = getMonoTime()
      sisSealAccumUs += inMicroseconds(tSeal1 - tSeal0)
      totalNetSisDiffsExpanded += netDiffs
      discard store.sweepGcStage1Tombstone()
      store.advanceEpoch()
      discard store.sweepGcStage2Reclaim()

  pb.flushOpenPacket()
  let tRo1 = getMonoTime()
  let rocaosElapsedMs = float(inMicroseconds(tRo1 - tRo0)) / 1000.0
  let rocaosSisSealMs = float(sisSealAccumUs) / 1000.0
  let rocaosHotPathMs = rocaosElapsedMs - rocaosSisSealMs

  # Wire accounting: commit cell packets + any initial bulk base pack entries streamed out-of-band
  var zeroPadCommitWireBytes = 0
  var fixed1280PaddedCommitWireBytes = 0
  for pkt in pb.flushed:
    zeroPadCommitWireBytes += packetWireBytes(pkt)
    fixed1280PaddedCommitWireBytes += Ipv6MinMtuBytes

  # --- Arm 2: Incremental LooseGitTreeStore Baseline (CAOS `loose-object-store.md`) ---
  type IncGitDir = ref object
    dirty: bool
    cachedDigest: Digest256
    files: Table[string, Digest256]
    subdirs: Table[string, IncGitDir]

  proc newIncGitDir(): IncGitDir =
    new(result)
    result.dirty = true
    result.files = initTable[string, Digest256]()
    result.subdirs = initTable[string, IncGitDir]()

  var incRoot = newIncGitDir()
  var liveMap = initTable[string, seq[byte]]()
  var allMintedGitTrees = initHashSet[Digest256]()
  var allMintedGitBlobs = initHashSet[Digest256]()
  var totalLooseGitUniqueObjectBytes = 0
  var interiorGitTreesMinted = 0

  proc flushDirtyGitSpine(node: IncGitDir, isRoot: bool): Digest256 =
    if not node.dirty:
      return node.cachedDigest
    type ChildEntry = tuple[sortKey, name: string, isDir: bool, digest: Digest256]
    var items = newSeqOfCap[ChildEntry](node.files.len + node.subdirs.len)
    for fname, fdig in node.files:
      items.add((fname, fname, false, fdig))
    for dname, sub in node.subdirs:
      let sdig = flushDirtyGitSpine(sub, isRoot = false)
      items.add((dname & "/", dname, true, sdig))
    items.sort(proc(a, b: ChildEntry): int = cmp(a.sortKey, b.sortKey))
    var body: seq[byte]
    for it in items:
      let prefix = (if it.isDir: "40000 " else: "100644 ") & it.name & "\x00"
      for ch in prefix: body.add(byte(ord(ch)))
      for b in it.digest: body.add(b)
    let (dig, rawObj) = gitObjectDigest("tree", body)
    if dig notin allMintedGitTrees:
      allMintedGitTrees.incl(dig)
      totalLooseGitUniqueObjectBytes += rawObj.len
      if not isRoot:
        inc interiorGitTreesMinted
    node.cachedDigest = dig
    node.dirty = false
    dig

  var lastIncRootDigest: Digest256
  let tGit0 = getMonoTime()
  for idx, op in ops:
    liveMap[op.path] = op.payload
    let (blobDig, blobRaw) = gitObjectDigest("blob", op.payload)
    if blobDig notin allMintedGitBlobs:
      allMintedGitBlobs.incl(blobDig)
      totalLooseGitUniqueObjectBytes += blobRaw.len

    let clean = op.path.strip(chars = {'/'})
    let parts = clean.split('/')
    var cur = incRoot
    cur.dirty = true
    for i in 0 ..< parts.high:
      let seg = parts[i]
      if seg notin cur.subdirs:
        cur.subdirs[seg] = newIncGitDir()
      cur = cur.subdirs[seg]
      cur.dirty = true
    cur.files[parts[^1]] = blobDig
    lastIncRootDigest = flushDirtyGitSpine(incRoot, isRoot = true)
  let tGit1 = getMonoTime()
  let gitIncrementalElapsedMs = float(inMicroseconds(tGit1 - tGit0)) / 1000.0

  # Verify exact Git root SHA-256 equivalence across RoCAOS + Git Pack-Deltas and LooseGitTreeStore!
  let finalEdgeGit = materializeGitTreeForHandle(store, "main/work")
  let finalRefGit  = materializeGitTreeFromEntries(liveMap)
  doAssert lastIncRootDigest == finalRefGit.rootTreeDigest
  doAssert finalEdgeGit.rootTreeDigest == finalRefGit.rootTreeDigest

  # --- Arm 3: 20 Sequential 7-Byte Edits on a 24 KiB File (Standard Git Pack-Delta vs Loose Whole-Blob) ---
  var docBuf = makeBytes(rng, 24576)
  var baseDoc = docBuf
  var totalGitDeltaEditBytes = 0
  var totalWholeBlobRewriteBytes = 0
  var totalRoCaosDeltaPacketWireBytes = 0

  for editIdx in 0 ..< 20:
    let insPos = 64 + editIdx * 137
    var nextDoc = newSeq[byte](docBuf.len + 7)
    for i in 0 ..< insPos: nextDoc[i] = docBuf[i]
    for i in 0 ..< 7: nextDoc[insPos + i] = byte((editIdx * 31 + i + 1) and 0xFF)
    for i in insPos ..< docBuf.len: nextDoc[i + 7] = docBuf[i]

    let dBytes = createGitDelta(baseDoc, nextDoc)
    var checkDoc: seq[byte]
    doAssert applyGitDelta(baseDoc, dBytes, checkDoc) and checkDoc == nextDoc
    totalGitDeltaEditBytes += dBytes.len
    totalWholeBlobRewriteBytes += nextDoc.len
    let dCells = encodeGitRefDeltaCommit(1'u32, gitBlobDigestOnly(baseDoc), dBytes, ipDst, samplePath)
    totalRoCaosDeltaPacketWireBytes += WireHeaderBytes + dCells.len * CellBytes

    baseDoc = nextDoc
    docBuf = nextDoc

  let wireSavingsPct = 100.0 * (1.0 - float(zeroPadCommitWireBytes) / float(fixed1280PaddedCommitWireBytes))
  let naivePerWriteSisBlocks = totalLiquidSignedOps * 128
  let twoGearSeal100Blocks = totalLiquidSignedOps * 2 + totalNetSisDiffsExpanded * 128
  let survivingKeysCount = store.handles["main/work"].entries.len
  let twoGearSessionSealBlocks = totalLiquidSignedOps * 2 + survivingKeysCount * 128

  let rocaosTotalPackedStoreBytes = store.stats.cellsAppendedToSlabs * CellBytes + store.stats.packSlabBytesAppended
  let rocaosTotalPageAllocStoreBytes = store.stats.pagesAllocated * PageBytes + store.stats.packSlabBytesAppended

  let report = %*{
    "alphabet": {
      "prime_P": P83,
      "inv2_mod_P": Inv2Mod83,
      "cell_bytes": CellBytes,
      "bits_per_cell": 408.0025,
      "content_invariant_bits": 204.0012,
      "rotary_phase_bits": 204.0012,
      "complex_unit_circle_order": 84
    },
    "microbenchmarks_ns_per_op": {
      "argtree_curry_counter_rotation_ns": curryNs,
      "overlay_ipv6_rehome_rotation_ns": rehomeNs,
      "keyless_inline_cell_verify_ns": inspectInlineNs,
      "sl2_deep_ast_division_free_splice_ns": sl2SpliceNs
    },
    "replay_1000_writes": {
      "total_writes": TotalWrites,
      "inline_bodyless_1cell_commits": inlineBodylessCommits,
      "single_packet_raw_commits": singlePacketRawCommits,
      "single_packet_git_ref_delta_commits": singlePacketGitDeltaCommits,
      "initial_bulk_base_pack_slab_commits": bulkBaseSlabCommits,
      "rocaos_full_pipeline_elapsed_ms": rocaosElapsedMs,
      "rocaos_liquid_wire_gitdelta_gc_ms": rocaosHotPathMs,
      "rocaos_1024lane_sis_seal_ms": rocaosSisSealMs,
      "incremental_git_inmem_sha256_ms": gitIncrementalElapsedMs,
      "rocaos_interior_git_trees_created": store.stats.interiorGitTreesCreated,
      "git_baseline_unique_trees_minted": allMintedGitTrees.len,
      "git_baseline_interior_trees_minted": interiorGitTreesMinted,
      "git_baseline_unique_blobs_minted": allMintedGitBlobs.len,
      "git_tree_fraction_of_all_objects": float(allMintedGitTrees.len) / float(allMintedGitTrees.len + allMintedGitBlobs.len),
      "rocaos_4kib_cell_pages_allocated": store.stats.pagesAllocated,
      "rocaos_cells_in_slabs": store.stats.cellsAppendedToSlabs,
      "rocaos_cell_slab_packed_bytes": store.stats.cellsAppendedToSlabs * CellBytes,
      "rocaos_pack_delta_slab_bytes": store.stats.packSlabBytesAppended,
      "rocaos_total_packed_store_bytes": rocaosTotalPackedStoreBytes,
      "rocaos_total_page_aligned_store_bytes": rocaosTotalPageAllocStoreBytes,
      "git_loose_baseline_unique_object_bytes": totalLooseGitUniqueObjectBytes,
      "disk_reduction_vs_loose_git_packed_x": float(totalLooseGitUniqueObjectBytes) / float(max(1, rocaosTotalPackedStoreBytes)),
      "disk_reduction_vs_loose_git_page_aligned_x": float(totalLooseGitUniqueObjectBytes) / float(max(1, rocaosTotalPageAllocStoreBytes)),
      "canonical_c_dedup_hits": store.stats.canonicalDedupHits,
      "two_gear_signed_ring_updates": totalLiquidSignedOps,
      "two_gear_net_sis_diffs_expanded_seal100": totalNetSisDiffsExpanded,
      "naive_per_write_sis_sha256_blocks": naivePerWriteSisBlocks,
      "two_gear_seal100_sha256_blocks": twoGearSeal100Blocks,
      "two_gear_seal100_block_reduction_x": float(naivePerWriteSisBlocks) / float(max(1, twoGearSeal100Blocks)),
      "two_gear_session_seal_sha256_blocks": twoGearSessionSealBlocks,
      "two_gear_session_seal_block_reduction_x": float(naivePerWriteSisBlocks) / float(max(1, twoGearSessionSealBlocks)),
      "gc_tombstoned_currently": store.stats.tombstonedObjects,
      "gc_revived_objects": store.stats.revivedObjects,
      "gc_reclaimed_objects": store.stats.reclaimedObjects,
      "final_git_root_sha256_match": true,
      "final_git_root_sha256": digestToHex(finalEdgeGit.rootTreeDigest)
    },
    "wire_and_git_pack_delta_controls": {
      "commit_packets_sent": pb.flushed.len,
      "zero_padding_k64_commit_wire_bytes": zeroPadCommitWireBytes,
      "fixed_1280_padded_commit_wire_bytes": fixed1280PaddedCommitWireBytes,
      "zero_padding_wire_savings_pct": wireSavingsPct,
      "edits20_on_24kib_git_delta_raw_bytes_total": totalGitDeltaEditBytes,
      "edits20_on_24kib_rocaos_packet_wire_bytes_total": totalRoCaosDeltaPacketWireBytes,
      "edits20_on_24kib_loose_whole_blob_bytes_total": totalWholeBlobRewriteBytes,
      "edits20_git_delta_compression_vs_loose_x": float(totalWholeBlobRewriteBytes) / float(max(1, totalGitDeltaEditBytes))
    }
  }

  let outPath = currentSourcePath().parentDir().parentDir() / "results" / "rocaos_benchmark.json"
  writeFile(outPath, report.pretty() & "\n")
  echo report.pretty()

when isMainModule:
  main()
