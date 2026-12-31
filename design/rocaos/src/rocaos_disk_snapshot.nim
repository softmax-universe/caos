# Included by `rocaos_disk.nim`: `index.snap` (`RIS1`) serializer and deserializer.

# ---------------------------------------------------------------------------
# 6. `index.snap` (`RIS1`) Atomic Snapshot Serializer & Fast-Startup Deserializer
# ---------------------------------------------------------------------------

proc encodeIndexSnapshotImage(ds: RoCaosDiskStore, lastWalTag16: array[16, byte]): seq[byte] =
  let st = ds.store
  result = newSeqOfCap[byte](4096 + st.gitObjects256.len * 128)
  for ch in IndexSnapshotMagic:
    result.add(byte(ord(ch)))
  var recipeIds: seq[Digest256]
  for oid, grec in st.gitObjects256.hot:
    if grec.isTreeRecipe and grec.lifecycle != olcReclaimed: recipeIds.add(oid)
  recipeIds.sort(proc(a, b: Digest256): int = cmp(oidHex(a), oidHex(b)))
  let cold = ds.cold != nil and (ds.cold.counts[ColdLoc] > 0)
  result.putU32BE(if st.historyShallow: IndexSnapshotVersionHorizon
                  else: IndexSnapshotVersionSegmentedWal)
  result.putU64BE(ds.walEndOffset)
  result.putU64BE(ds.cellsEndCount)
  result.putI64BE(ds.maxSegmentBytes)
  result.putU32BE(ds.activeSegId)
  result.putI32BE(int32(ds.segmentsUnlinkedTotal))
  for b in lastWalTag16:
    result.add(b)
  result.putU32BE(ds.walSegId)
  if st.historyShallow:
    result.putI32BE(int32(st.commitHorizonDepth))

  # Store configuration & statistics
  result.add(uint8(ord(st.ringKind)) or (if cold: IndexSnapshotColdFlag else: 0'u8))
  result.putI32BE(int32(st.graceEpochs))
  result.putI32BE(int32(st.currentEpoch))
  result.putI64BE(int64(st.stats.packetsIngested))
  result.putI64BE(int64(st.stats.wirePayloadBytesIngested))
  result.putI64BE(int64(st.stats.cellsAppendedToSlabs))
  result.putI64BE(int64(st.stats.pagesAllocated))
  result.putI64BE(int64(st.stats.packSlabEntriesAppended))
  result.putI64BE(int64(st.stats.packSlabBytesAppended))
  result.putI64BE(int64(st.stats.packSlabLiveBytes))
  result.putI64BE(int64(st.stats.singlePacketGitDeltasApplied))
  result.putI64BE(int64(st.stats.packSlabGitDeltasApplied))
  result.putI64BE(int64(st.stats.uniqueCanonicalObjects))
  result.putI64BE(int64(st.stats.canonicalDedupHits))
  result.putI64BE(int64(st.stats.reducerHijacksRejected))
  result.putI64BE(int64(st.stats.corruptedCellsIsolated))
  result.putI64BE(int64(st.stats.sealsEmitted))
  result.putI64BE(int64(st.stats.conflictsEmitted))
  result.putI64BE(int64(st.stats.tombstonedObjects))
  result.putI64BE(int64(st.stats.revivedObjects))
  result.putI64BE(int64(st.stats.reclaimedObjects))

  # Section 1: Segment Table
  var segIds: seq[uint32]
  for sid in ds.segments.keys: segIds.add(sid)
  segIds.sort()
  result.putU32BE(uint32(segIds.len))
  for sid in segIds:
    let seg = ds.segments[sid]
    result.putU32BE(seg.segId)
    result.putU64BE(seg.committedBytes)
    var sflags = 0'u8
    if seg.sealed:   sflags = sflags or 0x01'u8
    if seg.unlinked: sflags = sflags or 0x02'u8
    result.add(sflags)
    result.putI32BE(int32(seg.nonReclaimedRecordCount))
    result.putI64BE(seg.nonReclaimedRecordBytes)

  # Section 2: Canonical Cell Objects (`store.objects` + `canonicalCellSpans`), assigning `0 ..< objCount` indices
  var objIdxMap = initTable[CanonicalC32, uint32](max(16, st.objects.len * 2))
  var curObjIdx = 0'u32
  result.putU32BE(uint32(st.objects.len))
  for c, orec in st.objects.mpairs:
    objIdxMap[c] = curObjIdx
    inc curObjIdx
    result.putBytes32(c)
    result.add(uint8(ord(orec.lifecycle)))
    result.putI32BE(int32(orec.refCount))
    result.putI32BE(int32(orec.createdEpoch))
    result.putI32BE(int32(orec.tombstonedEpoch))
    result.putBytes32(orec.invariantDigest)
    var hasSpan = false
    var spanStart = 0'u64
    var spanCount = 0'u16
    if c in ds.canonicalCellSpans:
      hasSpan = true
      spanStart = ds.canonicalCellSpans[c].startIdx
      spanCount = ds.canonicalCellSpans[c].count
    elif orec.hasDiskCellSpan:
      hasSpan = true
      spanStart = orec.diskCellStartIdx
      spanCount = orec.diskCellCount
    if hasSpan:
      result.add(1'u8)
      result.putU64BE(spanStart)
      result.putU16BE(spanCount)
      if orec.invariantBytes.len == 32 and spanCount == 1'u16:
        result.add(1'u8)
        for b in orec.invariantBytes: result.add(b)
      else:
        result.add(0'u8)
    else:
      result.add(0'u8)
      if orec.lifecycle != olcReclaimed and orec.cellsLoaded:
        result.putU16BE(uint16(orec.rawCells.len))
        for cell in orec.rawCells: result.putCell64(cell)
        result.putU32BE(uint32(orec.invariantBytes.len))
        for b in orec.invariantBytes: result.add(b)
      else:
        result.putU16BE(0'u16)
        result.putU32BE(0'u32)

  # Section 3: Pack Blobs (`store.packBlobs`), assigning `0 ..< pbCount` indices & embedding `packObjectLocs`
  var pbIdxMap = initTable[Digest256, uint32](max(16, st.packBlobs.hot.len * 2))
  var curPbIdx = 0'u32
  result.putU32BE(uint32(st.packBlobs.hot.len))
  for oid, brec in st.packBlobs.hot.mpairs:
    pbIdxMap[oid] = curPbIdx
    inc curPbIdx
    result.putBytes32(oid)
    result.add(uint8(ord(brec.lifecycle)))
    result.add(uint8(ord(brec.kind)))
    result.putI32BE(int32(brec.refCount))
    result.putI32BE(int32(brec.createdEpoch))
    result.putI32BE(int32(brec.tombstonedEpoch))
    result.putI32BE(int32(brec.lastTouchedEpoch))
    result.putI32BE(int32(brec.chainDepth))
    result.putI32BE(int32(brec.uncompressedLen))
    result.add(if brec.storedInCellSlabs: 1'u8 else: 0'u8)
    result.putU16BE(uint16(brec.carrierCells.len))
    for cc in brec.carrierCells:
      result.putU32BE(objIdxMap[cc])
    result.putI32BE(int32(brec.packSlabEntryBytes))
    if brec.kind == pskGitDelta:
      result.putBytes32(brec.baseBlobOid)
      result.add(if brec.hasPinnedBaseCell: 1'u8 else: 0'u8)
      if brec.hasPinnedBaseCell:
        result.putU32BE(objIdxMap[brec.pinnedBaseCellC])
    if oid in ds.packObjectLocs and not brec.storedInCellSlabs:
      let meta = ds.packObjectLocs[oid]
      result.add(1'u8)
      result.putU32BE(meta.segId)
      result.putU64BE(meta.offset)
      result.putI32BE(int32(meta.recBytes))
    else:
      result.add(0'u8)

  # Section 4: Non-`packBlobs` `256-Bit` Git Objects (`gokTree`, `gokCommit`)
  var nonPbGitCount = 0'u32
  for _, grec in st.gitObjects256.hot.mpairs:
    if not grec.backedByPackBlobs:
      inc nonPbGitCount
  result.putU32BE(nonPbGitCount)
  for oid, grec in st.gitObjects256.hot.mpairs:
    if grec.backedByPackBlobs:
      continue
    result.putBytes32(oid)
    result.add(uint8(ord(grec.kind)))
    result.add(uint8(ord(grec.lifecycle)))
    result.putI32BE(int32(grec.createdEpoch))
    result.putI32BE(int32(grec.tombstonedEpoch))
    result.putI32BE(int32(grec.lastTouchedEpoch))
    result.putI32BE(int32(grec.uncompressedLen))
    if oid in ds.packObjectLocs:
      let meta = ds.packObjectLocs[oid]
      result.add(1'u8)
      result.putU32BE(meta.segId)
      result.putU64BE(meta.offset)
      result.putI32BE(int32(meta.recBytes))
    else:
      result.add(0'u8)

    if grec.lifecycle != olcReclaimed:
      case grec.kind
      of gokBlob:
        discard
      of gokTree:
        let listed = if grec.isTreeRecipe: 0 else: grec.treeEntries.len
        result.putU32BE(uint32(listed))
        for te in grec.treeEntries.toOpenArray(0, listed - 1):
          result.putString16(te.mode)
          result.putString16(te.name)
          result.putBytes32(te.childOid)
      of gokCommit:
        result.putBytes32(grec.commitTreeOid)
        result.putU16BE(uint16(grec.commitParents.len))
        for p in grec.commitParents:
          result.putBytes32(p)

  # Section 6: Pinned `256-Bit` Git Refs (`store.gitRefs256`)
  result.putU32BE(uint32(st.gitRefs256.len))
  for refName, targetOid in st.gitRefs256:
    result.putString16(refName)
    result.putBytes32(targetOid)

  # Section 7: Handles (`store.handles`)
  result.putU32BE(uint32(st.handles.len))
  for hid, h in st.handles:
    result.putString16(hid)
    result.add(uint8(ord(h.pinnedReducer)))
    result.putU32BE(h.ownerAcl)
    result.add(uint8(ord(h.ringKind)))
    for i in 0 ..< LiquidLanes:
      result.putU32BE(h.liquidRing.lanes[i])
    for i in 0 ..< SolidLanes:
      result.putU32BE(h.solidRing.lanes[i])
    result.putU64BE(h.logSl2.a)
    result.putU64BE(h.logSl2.b)
    result.putU64BE(h.logSl2.c)
    result.putU64BE(h.logSl2.d)
    result.putU64BE(h.nextLogSeq)
    result.add(if h.hasHeadCommit: 1'u8 else: 0'u8)
    result.putBytes32(h.headCommitC)
    result.putI32BE(int32(h.liquidOpsSinceSeal))
    result.putI32BE(int32(h.solidDiffsExpandedTotal))

    var sortedEntryKeys: seq[string]
    for path in h.entries.keys:
      sortedEntryKeys.add(path)
    if h.pinnedReducer == mrArgTreeCurry:
      sortedEntryKeys.sort()
    result.putU32BE(uint32(sortedEntryKeys.len))
    for path in sortedEntryKeys:
      let ent = h.entries[path]
      let sameDigestAsObj = (ent.payloadDigest == st.objects[ent.canonical].invariantDigest)
      var eflags = 0'u8
      if ent.hasGitBlob:  eflags = eflags or 0x01'u8
      if sameDigestAsObj: eflags = eflags or 0x02'u8
      result.putString16(path)
      for b in ent.argCoords: result.add(b)
      result.putCell64(ent.cell)
      result.putU32BE(objIdxMap[ent.canonical])
      result.add(eflags)
      if ent.hasGitBlob:
        result.putU32BE(pbIdxMap[ent.gitBlobOid])
      if not sameDigestAsObj:
        result.putBytes32(ent.payloadDigest)
      result.putU64BE(ent.hlcTick)

    result.putU32BE(uint32(h.pendingDiffs.len))
    for key, pd in h.pendingDiffs:
      result.putString16(key)
      var dflags = 0'u8
      if pd.hadAtLastSeal: dflags = dflags or 0x01'u8
      if pd.hasNow:        dflags = dflags or 0x02'u8
      result.add(dflags)
      result.putBytes32(pd.digestAtLastSeal)
      result.putBytes32(pd.digestNow)

    result.putU32BE(uint32(h.sealCells.len))
    for sc in h.sealCells:
      result.putCell64(sc)
    result.putU32BE(uint32(h.conflictCells.len))
    for cc in h.conflictCells:
      result.putCell64(cc)

  # Section 8: Extra `coordPathMap` overrides not already implied by `h.entries`
  var extraByHandle = initTable[string, seq[tuple[coords: ArgTreeCoords5, path: string]]]()
  for k, v in ds.coordPathMap.mpairs:
    var impliedByEntry = false
    if k.handleId in st.handles and v in st.handles[k.handleId].entries:
      if st.handles[k.handleId].entries[v].argCoords == k.coords:
        impliedByEntry = true
    if not impliedByEntry:
      extraByHandle.mgetOrPut(k.handleId, @[]).add((k.coords, v))
  result.putU32BE(uint32(extraByHandle.len))
  for chid, list in extraByHandle.mpairs:
    result.putString16(chid)
    result.putU32BE(uint32(list.len))
    for item in list:
      for b in item.coords: result.add(b)
      result.putString16(item.path)

  # Section 9 (version >= 3): physical record table, including retained delta bases
  block:
    result.putU32BE(uint32(ds.packObjectLocs.hot.len))
    for oid, meta in ds.packObjectLocs.hot:
      result.putBytes32(oid)
      result.putU32BE(meta.segId)
      result.putU64BE(meta.offset)
      result.putU32BE(uint32(meta.recBytes))
      result.add(meta.rpkKind)
      result.putU32BE(uint32(meta.uncompressedLen))
      result.putBytes32(meta.baseOid)

  if cold:
    result.putColdSection(ds)

  # Section 10 (version >= 4): recipe entries as step deltas, every base before the recipes built on it.
  # Lifecycle fields are in section 4, which lists no entries for a recipe.
  block:
    result.putU32BE(uint32(recipeIds.len))
    var written = initHashSet[Digest256]()
    for first in recipeIds:
      var chain: seq[Digest256]
      var inChain = initHashSet[Digest256]()
      var cur = first
      while cur notin written and cur notin inChain:
        chain.add(cur)
        inChain.incl(cur)
        let base = st.gitObjects256[cur].recipeBase
        if base notin st.gitObjects256 or not st.gitObjects256[base].isTreeRecipe or
           st.gitObjects256[base].lifecycle == olcReclaimed:
          break
        cur = base
      for i in countdown(chain.high, 0):
        let oid = chain[i]
        let base = st.gitObjects256[oid].recipeBase
        # A base that is not written yet closes a cycle of hints: write this one in full.
        if base in written:
          result.putTreeRecipe(oid, base, st.gitObjects256[base].treeEntries,
                               st.gitObjects256[oid].treeEntries)
        else:
          result.putTreeRecipe(oid, default(Digest256), [], st.gitObjects256[oid].treeEntries)
        written.incl(oid)

  # Section 11 (version >= 5): topologically ordered pinned mount snapshots + LtHash1024 workspaces
  block:
    proc putWorkspaceEntries(dst: var seq[byte], wsSt: LtWorkspaceState) =
      var lpaths: seq[string]
      for lp in wsSt.leaves.keys: lpaths.add(lp)
      lpaths.sort()
      dst.putU32BE(uint32(lpaths.len))
      for lp in lpaths:
        let lv = wsSt.leaves[lp]
        dst.putString16(lp)
        dst.putString16(lv.mode)
        dst.putBytes32(lv.oid)
      var mprefs: seq[string]
      for mp in wsSt.mounts.keys: mprefs.add(mp)
      mprefs.sort()
      dst.putU32BE(uint32(mprefs.len))
      for mp in mprefs:
        let mv = wsSt.mounts[mp]
        dst.putString16(mp)
        dst.putBytes32(mv.childStepId)
        dst.putString16(mv.childHintId)

    var allSnapIds: seq[Digest256]
    for sid in st.pinnedMountSnapshots.keys:
      allSnapIds.add(sid)
    allSnapIds.sort(proc(a, b: Digest256): int = cmp(digestToHex(a), digestToHex(b)))

    var orderedSnaps: seq[Digest256]
    var emittedSnaps = initHashSet[Digest256]()
    var visitingSnaps = initHashSet[Digest256]()
    proc emitSnapTopo(sid: Digest256) =
      if sid in emittedSnaps:
        return
      doAssert sid notin visitingSnaps, "Cycle in pinnedMountSnapshots during RIS1 v5 encode"
      doAssert sid in st.pinnedMountSnapshots, "Missing child pinnedMountSnapshot during RIS1 v5 encode"
      visitingSnaps.incl(sid)
      let snap = st.pinnedMountSnapshots[sid]
      var childPrefs: seq[string]
      for mp in snap.mounts.keys: childPrefs.add(mp)
      childPrefs.sort()
      for mp in childPrefs:
        emitSnapTopo(snap.mounts[mp].childStepId)
      visitingSnaps.excl(sid)
      emittedSnaps.incl(sid)
      orderedSnaps.add(sid)

    for sid in allSnapIds:
      emitSnapTopo(sid)

    result.putU32BE(uint32(orderedSnaps.len))
    for sid in orderedSnaps:
      let snap = st.pinnedMountSnapshots[sid]
      result.putBytes32(sid)
      result.add(if snap.sha1Namespace: 1'u8 else: 0'u8)
      let serLt = serializeLtHash1024(snap.ltHash)
      for b in serLt: result.add(b)
      putWorkspaceEntries(result, snap)

    var wsIds: seq[string]
    for wid in st.workspaces.keys: wsIds.add(wid)
    wsIds.sort()
    result.putU32BE(uint32(wsIds.len))
    for wid in wsIds:
      let ws = st.workspaces[wid]
      let sid = ws.state.stepId()
      let reusesPinned = ws.state.frozen and (sid in st.pinnedMountSnapshots) and
                         (st.pinnedMountSnapshots[sid] == ws.state)
      var wflags = 0'u8
      if ws.state.sha1Namespace: wflags = wflags or 0x01'u8
      if ws.state.frozen:        wflags = wflags or 0x02'u8
      if reusesPinned:           wflags = wflags or 0x04'u8
      result.putString16(wid)
      result.add(wflags)
      result.putBytes32(sid)
      let serLt = serializeLtHash1024(ws.state.ltHash)
      for b in serLt: result.add(b)
      if not reusesPinned:
        putWorkspaceEntries(result, ws.state)

  # Trailing 16-byte SHA-256 snapshot checksum
  let snapTag = computeTag16(result)
  for b in snapTag:
    result.add(b)

proc pruneSupersededWalSegments(ds: RoCaosDiskStore) =
  ## Only after a durable `index.snap` covering `walSegId`: unlinks every older segment.
  var removed = false
  for segId in ds.walFirstSegId ..< ds.walSegId:
    if unlinkIdempotent(walSegmentPath(ds.dir, segId)):
      removed = true
  ds.walFirstSegId = ds.walSegId
  if removed:
    fsyncDirectory(ds.dir)
    ds.walHistoryPruned = true

proc reclaimDeadCells(ds: RoCaosDiskStore) =
  ## Rewrites `cells.slab` as a sparse file holding only the 4 KiB blocks of live cell spans.
  ## Cell indices do not move, so WAL records, `index.snap` and open readers stay valid (a
  ## reader keeps the old file through its descriptor).
  ##
  ## Only right after `writeIndexSnapshot`, and only once WAL history has been pruned: a
  ## byte-`0` replay needs every cell ever written, the snapshot needs the live ones.
  if not ds.walHistoryPruned or ds.pendingCellsBytes.len > 0:
    return
  const Block = int64(PageBytes)
  let st = ds.store
  var blocks: HashSet[int64]
  proc keep(startIdx: uint64, count: uint16) =
    if count > 0'u16:
      let first = int64(startIdx) * CellBytes div Block
      let last = (int64(startIdx + uint64(count)) * CellBytes - 1) div Block
      for b in first .. last: blocks.incl(b)
  for span in ds.canonicalCellSpans.values:
    keep(span.startIdx, span.count)
  for c, orec in st.objects.mpairs:
    if orec.lifecycle == olcReclaimed:
      orec.hasDiskCellSpan = false ## its cells may be dropped; a new life gets a new span
    elif orec.hasDiskCellSpan:
      keep(orec.diskCellStartIdx, orec.diskCellCount)

  var info: Stat
  if posix.fstat(ds.cellsFd, info) != 0:
    raiseOSError(osLastError(), "posix.fstat failed on cells.slab")
  let dead = int64(info.st_blocks) * 512 - int64(blocks.len) * Block
  if dead < max(CellReclaimMinBytes, int64(blocks.len) * Block):
    return ## amortizes the rewrite over at least as many dead bytes as live ones

  let size = int64(info.st_size)
  inc ds.snapshotWriteSeq
  let tmpPath = ds.dir / (CellsSlabTmpPrefix & $getCurrentProcessId() & "." & $ds.snapshotWriteSeq)
  let fd = posix.open(tmpPath.cstring, O_RDWR or O_CREAT or O_TRUNC, 0o644)
  if fd < 0:
    raiseOSError(osLastError(), "Failed to create " & tmpPath)
  try:
    ftruncateChecked(fd, size)
    var ordered = toSeq(blocks.items)
    ordered.sort()
    for b in ordered:
      let off = b * Block
      let want = int(min(Block, size - off))
      if want <= 0: continue
      let data = preadExactFd(ds.cellsFd, off, want)
      checkDiskInvariant(data.len == want, "Short read while compacting cells.slab")
      var done = 0
      while done < want:
        let rc = posix.pwrite(fd, unsafeAddr data[done], want - done, Off(off + done))
        if rc < 0:
          if errno == EINTR: continue
          raiseOSError(osLastError(), "posix.pwrite failed on " & tmpPath)
        done += rc
    fsyncChecked(fd)
    inc ds.fsyncCountCells
    if c_rename_atomic(tmpPath.cstring, ds.cellsPath.cstring) != 0:
      raiseOSError(osLastError(), "Atomic rename to cells.slab failed")
  except CatchableError:
    discard posix.close(fd)
    discard unlinkIdempotent(tmpPath)
    raise
  discard posix.close(ds.cellsFd)
  ds.cellsFd = fd
  discard seekEndChecked(fd)
  fsyncDirectory(ds.dir)

proc writeIndexSnapshot*(ds: RoCaosDiskStore) =
  ## Persists an atomic `RIS1` startup index snapshot (`index.snap`) after `ds.syncOrdered()`:
  ## writes `index.snap.tmp.<pid>.<seq>` -> `fsync` -> `close` -> `rename` -> `fsyncDirectory`.
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  ds.store.pruneUnreachablePinnedMountSnapshots()
  ds.flushDirtyTouchesToWal()
  ds.syncOrdered()
  ds.ridxSealPending()
  ds.settleCold()
  if ds.walSegId == 0'u32:
    # Move off the legacy single-file WAL so that this snapshot can supersede it.
    ds.rollWalSegment()
    ds.walEndOffset = ds.walSegBytes

  var lastWalTag16: array[16, byte]
  if ds.walEndOffset >= uint64(RecordTagBytes):
    let tagSeq = preadExactFd(ds.walFd, int64(ds.walEndOffset) - int64(RecordTagBytes), RecordTagBytes)
    doAssert tagSeq.len == RecordTagBytes
    for i in 0 ..< RecordTagBytes:
      lastWalTag16[i] = tagSeq[i]

  let img = ds.encodeIndexSnapshotImage(lastWalTag16)
  inc ds.snapshotWriteSeq
  let pid = getCurrentProcessId()
  let tmpPath = ds.dir / (IndexSnapshotTmpPrefix & $pid & "." & $ds.snapshotWriteSeq)
  let tmpFd = posix.open(tmpPath.cstring, O_WRONLY or O_CREAT or O_TRUNC, 0o644)
  if tmpFd < 0:
    raiseOSError(osLastError(), "Failed to create temporary index snapshot " & tmpPath)
  try:
    writeAllFd(tmpFd, img)
    fsyncChecked(tmpFd)
    inc ds.fsyncCountSnap
  finally:
    discard posix.close(tmpFd)

  if c_rename_atomic(tmpPath.cstring, ds.snapPath.cstring) != 0:
    discard unlinkIdempotent(tmpPath)
    raiseOSError(osLastError(), "Atomic rename to index.snap failed")
  fsyncDirectory(ds.dir)
  ds.walFramesSinceSnapshot = 0
  ds.snapColdSegs.clear()
  if ds.cold != nil:
    for s in ds.cold.segs:
      for m in s.mask:
        if m != 0:
          ds.snapColdSegs.incl(s.segId)
          break
  ds.pruneSupersededWalSegments()
  ds.reclaimDeadCells()

type
  WalSegmentPreScan = object
    unlinkedSegs: HashSet[uint32]
    sealedSegBytes: Table[uint32, uint64]
    seg1HasPackBytes: bool
    maxCommittedSegId: uint32
    firstStopOffset: int
    stoppedEarly: bool
    hasCellCommits: bool

  WalChunk = object
    ## The part of one WAL segment that lies in the replay buffer.
    segId: uint32
    fileStart: int64
    bufStart: int
    size: int64 ## Size of the segment file

  WalFiles = object
    fds: Table[uint32, cint]
    sizes: Table[uint32, int64]

  ParsedIndexSnapshot = object
    snapWalSegId: uint32
    snapWalOffset: uint64
    snapCellsCount: uint64
    maxSegmentBytes: int64
    activeSegId: uint32
    segmentsUnlinkedTotal: int
    lastWalTag16: array[16, byte]
    store: RoCaosStore
    segments: Table[uint32, PackSegmentInfo]
    packObjectLocs: TierTable[PackRecordMeta]
    packBlobLocs: TierTable[PackSlabLoc]
    canonicalCellSpans: Table[CanonicalC32, tuple[startIdx: uint64, count: uint16]]
    coordPathMap: Table[tuple[handleId: string, coords: ArgTreeCoords5], string]
    cold: ColdTier

func safeSnapTableCap(cnt: uint64): int {.inline.} =
  max(16, int(min(cnt * 2'u64, 16_777_216'u64)))

proc hasValidWalFrameAfter(walSlice: openArray[byte], searchFrom: int): bool =
  ## Scans `walSlice[searchFrom .. ^1]` byte-by-byte for any header- and 128-bit-tag-valid
  ## `RWL1` frame. Distinguishes mid-WAL corruption from an actual torn tail frame.
  if searchFrom >= walSlice.len or walSlice.len - max(0, searchFrom) < WalMinRecordBytes:
    return false
  var off = max(0, searchFrom)
  let limit = walSlice.len - WalMinRecordBytes
  while off <= limit:
    if walSlice[off] != byte(ord('R')) or walSlice[off + 1] != byte(ord('W')) or
       walSlice[off + 2] != byte(ord('L')) or walSlice[off + 3] != byte(ord('1')):
      inc off
      continue
    var hdrPos = off + 4
    var bodyLenU32: uint32
    if (not readU32BE(walSlice, hdrPos, bodyLenU32)) or
       int(bodyLenU32) < WalCommonBodyHeaderBytes or
       int64(bodyLenU32) > MaxSlabPayloadBytes:
      inc off
      continue
    let bodyLen = int(bodyLenU32)
    let recTotal = WalHeaderBytes + bodyLen + RecordTagBytes
    if off + recTotal > walSlice.len:
      inc off
      continue
    var pos = off + WalHeaderBytes
    let opByte = walSlice[pos]; inc pos
    let rkByte = walSlice[pos]; inc pos
    var recGraceU16: uint16
    var reqActiveSegId: uint32
    if opByte > uint8(ord(high(WalOpKind))) or
       rkByte > uint8(ord(high(RingModulusKind))) or
       (not readU16BE(walSlice, pos, recGraceU16)) or recGraceU16 == 0'u16 or
       (not readU32BE(walSlice, pos, reqActiveSegId)) or reqActiveSegId == 0'u32:
      inc off
      continue
    let expectedTag = computeTag16(walSlice.toOpenArray(off, off + WalHeaderBytes + bodyLen - 1))
    var gotTag: array[16, byte]
    var tagPos = off + WalHeaderBytes + bodyLen
    if readBytesFixed[16](walSlice, tagPos, gotTag) and gotTag == expectedTag:
      return true
    inc off
  false

proc preScanWalSegments(walSlice: openArray[byte]): WalSegmentPreScan =
  ## Pre-scans checksum-valid `RWL1` frames for:
  ##   - `unlinkedSegs` (`walUnlinkPackSegment` & `walEvacuatePackSegment`),
  ##   - `sealedSegBytes` (`walRollPackSegment(sealedSegId, sealedBytes, newSegId)`),
  ##   - `seg1HasPackBytes` (whether any checksum-valid frame references pack bytes in seg `1` or rolls past seg `1`),
  ##   - mid-WAL corruption lookahead (refuses with `RoCaosCorruptionError` if a valid `RWL1` frame follows a bad byte).
  result.unlinkedSegs = initHashSet[uint32]()
  result.sealedSegBytes = initTable[uint32, uint64]()
  result.maxCommittedSegId = 1'u32
  var wOff = 0
  while wOff + WalMinRecordBytes <= walSlice.len:
    if walSlice[wOff + 0] != byte(ord('R')) or walSlice[wOff + 1] != byte(ord('W')) or
       walSlice[wOff + 2] != byte(ord('L')) or walSlice[wOff + 3] != byte(ord('1')):
      break
    var hdrPos = wOff + 4
    var bodyLenU32: uint32
    if not readU32BE(walSlice, hdrPos, bodyLenU32): break
    if int(bodyLenU32) < WalCommonBodyHeaderBytes or int64(bodyLenU32) > MaxSlabPayloadBytes:
      break
    let bodyLen = int(bodyLenU32)
    let recTotal = WalHeaderBytes + bodyLen + RecordTagBytes
    if wOff + recTotal > walSlice.len:
      break
    let expectedTag = computeTag16(walSlice.toOpenArray(wOff, wOff + WalHeaderBytes + bodyLen - 1))
    var gotTag: array[16, byte]
    var tagPos = wOff + WalHeaderBytes + bodyLen
    if not readBytesFixed[16](walSlice, tagPos, gotTag) or gotTag != expectedTag:
      break
    if walSlice[wOff + WalHeaderBytes] == uint8(ord(walSegmentHeader)):
      wOff += recTotal ## written around a rollover: its watermarks commit nothing
      continue
    var hdrBodyPos = wOff + WalHeaderBytes + 4
    var reqActiveSegId: uint32
    var reqPackEnd, reqCellsEnd: uint64
    if readU32BE(walSlice, hdrBodyPos, reqActiveSegId) and
       readU64BE(walSlice, hdrBodyPos, reqPackEnd) and
       readU64BE(walSlice, hdrBodyPos, reqCellsEnd):
      if (reqActiveSegId == 1'u32 and reqPackEnd > 0'u64) or reqActiveSegId > 1'u32:
        result.seg1HasPackBytes = true
      if reqActiveSegId > result.maxCommittedSegId:
        result.maxCommittedSegId = reqActiveSegId
      if reqCellsEnd > 0'u64:
        result.hasCellCommits = true
    let opByte = walSlice[wOff + WalHeaderBytes]
    if opByte <= uint8(ord(high(WalOpKind))):
      let op = WalOpKind(opByte)
      var payloadPos = wOff + WalHeaderBytes + WalCommonBodyHeaderBytes
      let bodyEnd = wOff + WalHeaderBytes + bodyLen
      if op == walRollPackSegment and payloadPos + 16 == bodyEnd:
        var sealedSegId, newSegId: uint32
        var sealedBytes: uint64
        if readU32BE(walSlice, payloadPos, sealedSegId) and
           readU64BE(walSlice, payloadPos, sealedBytes) and
           readU32BE(walSlice, payloadPos, newSegId) and
           sealedSegId >= 1'u32 and newSegId == sealedSegId + 1'u32:
          result.sealedSegBytes[sealedSegId] = sealedBytes
          if newSegId > result.maxCommittedSegId:
            result.maxCommittedSegId = newSegId
          if sealedSegId == 1'u32:
            result.seg1HasPackBytes = true
      elif op == walUnlinkPackSegment and payloadPos + 4 == bodyEnd:
        var uSeg: uint32
        if readU32BE(walSlice, payloadPos, uSeg) and uSeg >= 1'u32:
          result.unlinkedSegs.incl(uSeg)
      elif op == walEvacuatePackSegment and payloadPos + 8 <= bodyEnd:
        var oldSeg: uint32
        if readU32BE(walSlice, payloadPos, oldSeg) and oldSeg >= 1'u32:
          result.unlinkedSegs.incl(oldSeg)
    wOff += recTotal
  result.firstStopOffset = wOff
  result.stoppedEarly = (wOff < walSlice.len)
  if result.stoppedEarly and hasValidWalFrameAfter(walSlice, wOff + 1):
    raiseDiskCorruption(
      "Mid-file corruption in handles.wal: valid RWL1 frame follows corrupt byte at offset " & $wOff
    )

proc verifyCommittedSegmentsPresentOnDisk(scan: WalSegmentPreScan,
                                          diskSegSizes: Table[uint32, int64],
                                          checkSeg1: bool = true) =
  for sid, reqBytes in scan.sealedSegBytes:
    if sid notin scan.unlinkedSegs:
      checkNoDiskCorruption(
        sid in diskSegSizes and diskSegSizes[sid] >= int64(reqBytes),
        "Missing or truncated committed sealed pack segment " & packSegmentFileName(sid)
      )
  if checkSeg1 and (1'u32 notin scan.unlinkedSegs):
    if scan.seg1HasPackBytes or (diskSegSizes.len > 0 and 1'u32 notin diskSegSizes):
      checkNoDiskCorruption(
        1'u32 in diskSegSizes,
        "Missing committed pack segment " & packSegmentFileName(1'u32)
      )

proc validWalFrameLen(buf: openArray[byte], at: int): int =
  ## Length of the tag-valid `RWL1` frame at `at`, or `0`.
  if at + WalMinRecordBytes > buf.len or buf[at] != byte(ord('R')) or
     buf[at + 1] != byte(ord('W')) or buf[at + 2] != byte(ord('L')) or buf[at + 3] != byte(ord('1')):
    return 0
  var pos = at + 4
  var bodyLen: uint32
  if not readU32BE(buf, pos, bodyLen) or int(bodyLen) < WalCommonBodyHeaderBytes or
     int64(bodyLen) > MaxSlabPayloadBytes:
    return 0
  let total = WalHeaderBytes + int(bodyLen) + RecordTagBytes
  if at + total > buf.len:
    return 0
  let tag = computeTag16(buf.toOpenArray(at, at + total - RecordTagBytes - 1))
  for i in 0 ..< RecordTagBytes:
    if buf[at + total - RecordTagBytes + i] != tag[i]:
      return 0
  total

proc readWalChunks(wal: WalFiles, fromSegId: uint32, fromOff: int64,
                   buf: var seq[byte], chunks: var seq[WalChunk]) =
  ## Concatenates the segments from `(fromSegId, fromOff)` on, refusing a gap in the sequence
  ## or a segment whose header does not match the predecessor on disk.
  buf = @[]
  chunks = @[]
  var ids: seq[uint32]
  for id in wal.sizes.keys:
    if id >= fromSegId: ids.add(id)
  ids.sort()
  for k, id in ids:
    if k > 0:
      checkNoDiskCorruption(id == ids[k - 1] + 1'u32,
        "Missing WAL segment " & walSegmentFileName(ids[k - 1] + 1'u32))
    let start = if id == fromSegId: fromOff else: 0'i64
    let size = wal.sizes[id]
    let at = buf.len
    chunks.add(WalChunk(segId: id, fileStart: start, bufStart: at, size: size))
    if size > start:
      buf.add(preadExactFd(wal.fds[id], start, int(size - start)))
    if k == 0:
      continue
    let frameLen = validWalFrameLen(buf, at)
    if frameLen == 0:
      continue ## torn or damaged: replay decides which
    let body = at + WalHeaderBytes + WalCommonBodyHeaderBytes
    let prevId = id - 1'u32
    let prevSize = wal.sizes[prevId]
    var pos = body
    var namedId: uint32
    var namedLen: uint64
    var ok = buf[at + WalHeaderBytes] == uint8(ord(walSegmentHeader)) and
             frameLen == WalMinRecordBytes + 4 + 8 + RecordTagBytes and
             readU32BE(buf, pos, namedId) and readU64BE(buf, pos, namedLen) and
             namedId == prevId and namedLen == uint64(prevSize)
    if ok and prevSize >= int64(RecordTagBytes):
      let tail = preadExactFd(wal.fds[prevId], prevSize - RecordTagBytes, RecordTagBytes)
      ok = tail.len == RecordTagBytes
      for i in 0 ..< tail.len:
        ok = ok and tail[i] == buf[pos + i]
    checkNoDiskCorruption(ok,
      "WAL segment " & walSegmentFileName(id) & " does not continue " & walSegmentFileName(prevId))

proc startsWithSegmentHeader(wal: WalFiles, segId: uint32): bool =
  if wal.sizes.getOrDefault(segId) < int64(WalMinRecordBytes):
    return false
  let head = preadExactFd(wal.fds[segId], 0, WalHeaderBytes + 1)
  head.len == WalHeaderBytes + 1 and head[WalHeaderBytes] == uint8(ord(walSegmentHeader))

proc tryDecodeAndValidateIndexSnapshot(dir: string, wal: WalFiles,
                                       origCellsBytes: int64,
                                       diskSegSizes: Table[uint32, int64],
                                       outSnap: var ParsedIndexSnapshot,
                                       outTailWalBuf: var seq[byte],
                                       outTailChunks: var seq[WalChunk],
                                       outTailScan: var WalSegmentPreScan): bool =
  let snapPath = dir / IndexSnapshotFileName
  let sfd = posix.open(snapPath.cstring, O_RDONLY)
  if sfd < 0:
    return false
  var buf: seq[byte]
  try:
    buf = readEntireFd(sfd)
  finally:
    discard posix.close(sfd)

  if buf.len < 8 + RecordTagBytes:
    return false
  if buf[0] != byte(ord('R')) or buf[1] != byte(ord('I')) or
     buf[2] != byte(ord('S')) or buf[3] != byte(ord('1')):
    return false

  let payloadEnd = buf.len - RecordTagBytes
  let expectedTag = computeTag16(buf.toOpenArray(0, payloadEnd - 1))
  var gotTag: array[16, byte]
  var tagPos = payloadEnd
  if not readBytesFixed[16](buf, tagPos, gotTag) or gotTag != expectedTag:
    return false

  var pos = 4
  var ver: uint32
  if not readU32BE(buf, pos, ver) or
     ver notin [IndexSnapshotVersion, IndexSnapshotVersionSha1, IndexSnapshotVersionFramed,
                IndexSnapshotVersionRecipes, IndexSnapshotVersionWorkspaces,
                IndexSnapshotVersionSegmentedWal, IndexSnapshotVersionHorizon]:
    return false
  if not readU64BE(buf, pos, outSnap.snapWalOffset): return false
  if not readU64BE(buf, pos, outSnap.snapCellsCount): return false
  if not readI64BE(buf, pos, outSnap.maxSegmentBytes): return false
  if outSnap.maxSegmentBytes < MinMaxSegmentBytes: return false
  if not readU32BE(buf, pos, outSnap.activeSegId) or outSnap.activeSegId == 0'u32: return false
  var unlinkedTotI32: int32
  if not readI32BE(buf, pos, unlinkedTotI32) or unlinkedTotI32 < 0: return false
  outSnap.segmentsUnlinkedTotal = int(unlinkedTotI32)
  if not readBytesFixed[16](buf, pos, outSnap.lastWalTag16): return false
  outSnap.snapWalSegId = 0'u32 ## `v1`..`v5` describe the legacy `handles.wal`
  if ver >= IndexSnapshotVersionSegmentedWal and not readU32BE(buf, pos, outSnap.snapWalSegId):
    return false
  var horizonI32 = 0'i32
  if ver >= IndexSnapshotVersionHorizon and
     (not readI32BE(buf, pos, horizonI32) or horizonI32 < 0):
    return false

  # Cross-verify WAL & cells.slab watermarks before deserializing tables!
  if outSnap.snapCellsCount > uint64(origCellsBytes div int64(CellBytes)):
    return false
  let covSeg = outSnap.snapWalSegId
  if covSeg in wal.sizes:
    if outSnap.snapWalOffset > uint64(wal.sizes[covSeg]):
      return false
    if outSnap.snapWalOffset > 0'u64:
      if outSnap.snapWalOffset < uint64(WalMinRecordBytes):
        return false
      let diskTag = preadExactFd(wal.fds[covSeg],
        int64(outSnap.snapWalOffset) - int64(RecordTagBytes), RecordTagBytes)
      if diskTag.len != RecordTagBytes:
        return false
      for i in 0 ..< RecordTagBytes:
        if diskTag[i] != outSnap.lastWalTag16[i]:
          return false
  elif outSnap.snapWalOffset > 0'u64 or ver >= IndexSnapshotVersionSegmentedWal:
    return false

  # Pre-scan post-snapshot WAL tail (`O(tail)`) so any post-snapshot unlinks or newly sealed
  # segments are accounted for before verifying on-disk segment files (`design/caos-store-and-gc.md:83`).
  readWalChunks(wal, covSeg, int64(outSnap.snapWalOffset), outTailWalBuf, outTailChunks)
  outTailScan = preScanWalSegments(outTailWalBuf)
  verifyCommittedSegmentsPresentOnDisk(outTailScan, diskSegSizes, checkSeg1 = false)

  if pos >= payloadEnd: return false
  var rkByte = buf[pos]; inc pos
  let hasCold = (rkByte and IndexSnapshotColdFlag) != 0'u8
  rkByte = rkByte and not IndexSnapshotColdFlag
  if (hasCold and ver < IndexSnapshotVersionSegmentedWal) or rkByte > uint8(ord(high(RingModulusKind))): return false
  var graceI32, epochI32: int32
  if not readI32BE(buf, pos, graceI32) or graceI32 < 1: return false
  if not readI32BE(buf, pos, epochI32) or epochI32 < 0: return false

  var st = newRoCaosStore(graceEpochs = int(graceI32), ringKind = RingModulusKind(rkByte))
  st.currentEpoch = int(epochI32)
  st.commitHorizonDepth = int(horizonI32)
  st.historyShallow = ver >= IndexSnapshotVersionHorizon

  var statVals: array[18, int64]
  for i in 0 ..< 18:
    if not readI64BE(buf, pos, statVals[i]): return false
  st.stats.packetsIngested              = int(statVals[0])
  st.stats.wirePayloadBytesIngested     = int(statVals[1])
  st.stats.cellsAppendedToSlabs         = int(statVals[2])
  st.stats.pagesAllocated               = int(statVals[3])
  st.stats.packSlabEntriesAppended      = int(statVals[4])
  st.stats.packSlabBytesAppended        = int(statVals[5])
  st.stats.packSlabLiveBytes            = int(statVals[6])
  st.stats.singlePacketGitDeltasApplied = int(statVals[7])
  st.stats.packSlabGitDeltasApplied     = int(statVals[8])
  st.stats.uniqueCanonicalObjects       = int(statVals[9])
  st.stats.canonicalDedupHits           = int(statVals[10])
  st.stats.reducerHijacksRejected       = int(statVals[11])
  st.stats.corruptedCellsIsolated       = int(statVals[12])
  st.stats.sealsEmitted                 = int(statVals[13])
  st.stats.conflictsEmitted             = int(statVals[14])
  st.stats.tombstonedObjects            = int(statVals[15])
  st.stats.revivedObjects               = int(statVals[16])
  st.stats.reclaimedObjects             = int(statVals[17])

  # Section 1: Segment Table + physical segment size verification
  var segCount: uint32
  if not readU32BE(buf, pos, segCount) or segCount == 0'u32: return false
  if not hasRemainingRecords(uint64(segCount), 25, pos, payloadEnd): return false
  outSnap.segments = initTable[uint32, PackSegmentInfo](safeSnapTableCap(uint64(segCount)))
  for _ in 0'u32 ..< segCount:
    var sid: uint32
    var commBytes: uint64
    var recCntI32: int32
    var recBytesI64: int64
    if not readU32BE(buf, pos, sid) or sid == 0'u32 or sid > outSnap.activeSegId:
      return false
    if not readU64BE(buf, pos, commBytes): return false
    if pos >= payloadEnd: return false
    let sflags = buf[pos]; inc pos
    if not readI32BE(buf, pos, recCntI32) or recCntI32 < 0: return false
    if not readI64BE(buf, pos, recBytesI64) or recBytesI64 < 0: return false
    let isSealed = (sflags and 0x01'u8) != 0'u8
    let isUnlinked = (sflags and 0x02'u8) != 0'u8
    if (not isUnlinked) and (sid notin outTailScan.unlinkedSegs):
      if isSealed:
        checkNoDiskCorruption(
          sid in diskSegSizes and uint64(diskSegSizes[sid]) >= commBytes,
          "Missing or truncated committed sealed pack segment " & packSegmentFileName(sid)
        )
        if uint64(diskSegSizes[sid]) != commBytes:
          return false
      else:
        if sid in outTailScan.sealedSegBytes:
          let reqSealed = outTailScan.sealedSegBytes[sid]
          checkNoDiskCorruption(
            sid in diskSegSizes and uint64(diskSegSizes[sid]) >= reqSealed,
            "Missing or truncated committed sealed pack segment " & packSegmentFileName(sid)
          )
        else:
          checkNoDiskCorruption(
            sid in diskSegSizes,
            "Missing active pack segment " & packSegmentFileName(sid)
          )
          if uint64(diskSegSizes[sid]) < commBytes:
            return false
    outSnap.segments[sid] = PackSegmentInfo(
      segId: sid,
      fd: -1,
      committedBytes: commBytes,
      queuedEndOffset: commBytes,
      sealed: isSealed,
      unlinked: isUnlinked,
      nonReclaimedRecordCount: int(recCntI32),
      nonReclaimedRecordBytes: recBytesI64
    )
  if outSnap.activeSegId notin outSnap.segments:
    return false
  let actSeg = outSnap.segments[outSnap.activeSegId]
  if actSeg.unlinked or actSeg.sealed:
    return false

  # Section 2: Canonical Cell Objects (`0 ..< objCount`)
  var objCount: uint32
  if not readU32BE(buf, pos, objCount): return false
  if not hasRemainingRecords(uint64(objCount), 78, pos, payloadEnd): return false
  var objKeys = newSeq[CanonicalC32](int(objCount))
  st.objects = initTable[CanonicalC32, CanonicalObjectRecord](safeSnapTableCap(uint64(objCount)))
  outSnap.canonicalCellSpans = initTable[CanonicalC32, tuple[startIdx: uint64, count: uint16]](safeSnapTableCap(uint64(objCount)))
  for idx in 0 ..< int(objCount):
    var c: CanonicalC32
    var invDig: Digest256
    var refI32, crI32, tombI32: int32
    if not readBytesFixed[32](buf, pos, c): return false
    objKeys[idx] = c
    if pos >= payloadEnd: return false
    let lcByte = buf[pos]; inc pos
    if lcByte > uint8(ord(high(ObjectLifecycle))): return false
    if not readI32BE(buf, pos, refI32): return false
    if not readI32BE(buf, pos, crI32): return false
    if not readI32BE(buf, pos, tombI32): return false
    if not readBytesFixed[32](buf, pos, invDig): return false
    if pos >= payloadEnd: return false
    let hasSpan = buf[pos] != 0'u8; inc pos
    var orec = CanonicalObjectRecord(
      c: c,
      lifecycle: ObjectLifecycle(lcByte),
      refCount: int(refI32),
      createdEpoch: int(crI32),
      tombstonedEpoch: int(tombI32),
      invariantDigest: invDig
    )
    if hasSpan:
      var sStart: uint64
      var sCount: uint16
      if not readU64BE(buf, pos, sStart): return false
      if not readU16BE(buf, pos, sCount) or sCount == 0'u16: return false
      if sStart + uint64(sCount) > outSnap.snapCellsCount: return false
      if pos >= payloadEnd: return false
      let hasInv32 = buf[pos] != 0'u8; inc pos
      if hasInv32:
        var inv32: array[32, byte]
        if not readBytesFixed[32](buf, pos, inv32): return false
        orec.invariantBytes = @(inv32)
      orec.hasDiskCellSpan = true
      orec.diskCellStartIdx = sStart
      orec.diskCellCount = sCount
      orec.cellsLoaded = false
      if orec.lifecycle != olcReclaimed:
        outSnap.canonicalCellSpans[c] = (sStart, sCount)
    else:
      var rawCnt: uint16
      if not readU16BE(buf, pos, rawCnt): return false
      if not hasRemainingRecords(uint64(rawCnt), CellBytes, pos, payloadEnd): return false
      orec.rawCells = newSeq[RoCaosCell](int(rawCnt))
      for k in 0 ..< int(rawCnt):
        if not readCell64(buf, pos, orec.rawCells[k]): return false
      var invLen: uint32
      if not readU32BE(buf, pos, invLen) or int64(invLen) > MaxSlabPayloadBytes: return false
      if not hasRemainingRecords(uint64(invLen), 1, pos, payloadEnd): return false
      orec.invariantBytes = newSeq[byte](int(invLen))
      for k in 0 ..< int(invLen):
        orec.invariantBytes[k] = buf[pos + k]
      pos += int(invLen)
      orec.cellsLoaded = (rawCnt > 0'u16)
    st.objects[c] = ensureMove(orec)

  # Section 3: Pack Blobs (`0 ..< pbCount`) + `packObjectLocs` reconstruction
  var pbCount: uint32
  if not readU32BE(buf, pos, pbCount): return false
  if not hasRemainingRecords(uint64(pbCount), 66, pos, payloadEnd): return false
  var pbKeys = newSeq[Digest256](int(pbCount))
  st.packBlobs = initTierTable[PackBlobRecord](safeSnapTableCap(uint64(pbCount)))
  outSnap.packObjectLocs = initTierTable[PackRecordMeta](64)
  outSnap.packBlobLocs = initTierTable[PackSlabLoc](64)
  for idx in 0 ..< int(pbCount):
    var oid: Digest256
    if not readBytesFixed[32](buf, pos, oid): return false
    pbKeys[idx] = oid
    if pos + 2 > payloadEnd: return false
    let lcByte = buf[pos]; inc pos
    let pkByte = buf[pos]; inc pos
    if lcByte > uint8(ord(high(ObjectLifecycle))) or pkByte > uint8(ord(high(PackStorageKind))):
      return false
    var refI32, crI32, tombI32, touchI32, depthI32, uncompI32, entryBytesI32: int32
    if not readI32BE(buf, pos, refI32): return false
    if not readI32BE(buf, pos, crI32): return false
    if not readI32BE(buf, pos, tombI32): return false
    if not readI32BE(buf, pos, touchI32): return false
    if not readI32BE(buf, pos, depthI32): return false
    if not readI32BE(buf, pos, uncompI32): return false
    if pos >= payloadEnd: return false
    let inCellSlabs = buf[pos] != 0'u8; inc pos
    var carrierCnt: uint16
    if not readU16BE(buf, pos, carrierCnt): return false
    if not hasRemainingRecords(uint64(carrierCnt), 4, pos, payloadEnd): return false
    var carriers = newSeq[CanonicalC32](int(carrierCnt))
    for k in 0 ..< int(carrierCnt):
      var cIdx: uint32
      if not readU32BE(buf, pos, cIdx) or cIdx >= objCount: return false
      carriers[k] = objKeys[int(cIdx)]
    if not readI32BE(buf, pos, entryBytesI32): return false

    let pk = PackStorageKind(pkByte)
    var baseOid: Digest256
    var hasPinCell = false
    var pinCellC: CanonicalC32
    if pk == pskGitDelta:
      if not readBytesFixed[32](buf, pos, baseOid): return false
      if pos >= payloadEnd: return false
      hasPinCell = buf[pos] != 0'u8; inc pos
      if hasPinCell:
        var pinIdx: uint32
        if not readU32BE(buf, pos, pinIdx) or pinIdx >= objCount: return false
        pinCellC = objKeys[int(pinIdx)]

    if pos >= payloadEnd: return false
    let hasLoc = buf[pos] != 0'u8; inc pos
    var locSeg = 0'u32
    var locOff = 0'u64
    var locRecBytesI32 = 0'i32
    if hasLoc:
      if not readU32BE(buf, pos, locSeg): return false
      if not readU64BE(buf, pos, locOff): return false
      if not readI32BE(buf, pos, locRecBytesI32) or locRecBytesI32 < PackMinRecordBytes: return false
      if locSeg notin outSnap.segments or outSnap.segments[locSeg].unlinked:
        return false
      if locOff + uint64(locRecBytesI32) > outSnap.segments[locSeg].committedBytes:
        return false
      if ObjectLifecycle(lcByte) != olcReclaimed:
        let rkind =
          if pk == pskGitDelta: PackKindRefDelta
          else: rpkKindFor(gokBlob, isSha1Key(oid))
        outSnap.packObjectLocs[oid] = PackRecordMeta(
          segId: locSeg,
          offset: locOff,
          recBytes: int(locRecBytesI32),
          rpkKind: rkind,
          uncompressedLen: int(uncompI32),
          baseOid: baseOid
        )
        outSnap.packBlobLocs[oid] = (locSeg, locOff)

    var brec =
      case pk
      of pskFullBaseBlob:
        PackBlobRecord(
          gitBlobOid: oid,
          lifecycle: ObjectLifecycle(lcByte),
          refCount: int(refI32),
          createdEpoch: int(crI32),
          tombstonedEpoch: int(tombI32),
          lastTouchedEpoch: int(touchI32),
          chainDepth: int(depthI32),
          uncompressedLen: int(uncompI32),
          storedInCellSlabs: inCellSlabs,
          carrierCells: carriers,
          packSlabEntryBytes: int(entryBytesI32),
          hasDiskLoc: hasLoc,
          diskSegId: locSeg,
          diskRecOffset: locOff,
          payloadLoaded: false,
          kind: pskFullBaseBlob
        )
      of pskGitDelta:
        PackBlobRecord(
          gitBlobOid: oid,
          lifecycle: ObjectLifecycle(lcByte),
          refCount: int(refI32),
          createdEpoch: int(crI32),
          tombstonedEpoch: int(tombI32),
          lastTouchedEpoch: int(touchI32),
          chainDepth: int(depthI32),
          uncompressedLen: int(uncompI32),
          storedInCellSlabs: inCellSlabs,
          carrierCells: carriers,
          packSlabEntryBytes: int(entryBytesI32),
          hasDiskLoc: hasLoc,
          diskSegId: locSeg,
          diskRecOffset: locOff,
          payloadLoaded: false,
          kind: pskGitDelta,
          baseBlobOid: baseOid,
          hasPinnedBaseCell: hasPinCell,
          pinnedBaseCellC: pinCellC
        )
    st.packBlobs[oid] = ensureMove(brec)

  # Section 4: Unified `256-Bit` Git Object Index (seed from `packBlobs.mpairs`, then load `tree`/`commit`s)
  var goCount: uint32
  if not readU32BE(buf, pos, goCount): return false
  if not hasRemainingRecords(uint64(goCount), 51, pos, payloadEnd): return false
  st.gitObjects256 = initTierTable[GitObject256Record](safeSnapTableCap(uint64(pbCount) + uint64(goCount)))
  for oid, brec in st.packBlobs.hot.mpairs:
    st.gitObjects256[oid] = GitObject256Record(
      oid256: oid,
      kind: gokBlob,
      lifecycle: brec.lifecycle,
      createdEpoch: brec.createdEpoch,
      tombstonedEpoch: brec.tombstonedEpoch,
      lastTouchedEpoch: brec.lastTouchedEpoch,
      uncompressedLen: brec.uncompressedLen,
      backedByPackBlobs: true,
      hasDiskLoc: brec.hasDiskLoc,
      diskSegId: brec.diskSegId,
      diskRecOffset: brec.diskRecOffset,
      contentLoaded: false
    )
  for _ in 0'u32 ..< goCount:
    var oid: Digest256
    if not readBytesFixed[32](buf, pos, oid): return false
    if pos + 2 > payloadEnd: return false
    let gkByte = buf[pos]; inc pos
    let lcByte = buf[pos]; inc pos
    if gkByte > uint8(ord(high(GitObjectKind))) or lcByte > uint8(ord(high(ObjectLifecycle))):
      return false
    var crI32, tombI32, touchI32, uncompI32: int32
    if not readI32BE(buf, pos, crI32): return false
    if not readI32BE(buf, pos, tombI32): return false
    if not readI32BE(buf, pos, touchI32): return false
    if not readI32BE(buf, pos, uncompI32): return false
    if pos >= payloadEnd: return false
    let hasLoc = buf[pos] != 0'u8; inc pos
    var locSeg = 0'u32
    var locOff = 0'u64
    var locRecBytesI32 = 0'i32
    let gk = GitObjectKind(gkByte)
    let lc = ObjectLifecycle(lcByte)
    if hasLoc:
      if not readU32BE(buf, pos, locSeg): return false
      if not readU64BE(buf, pos, locOff): return false
      if not readI32BE(buf, pos, locRecBytesI32) or locRecBytesI32 < PackMinRecordBytes: return false
      if locSeg notin outSnap.segments or outSnap.segments[locSeg].unlinked:
        return false
      if locOff + uint64(locRecBytesI32) > outSnap.segments[locSeg].committedBytes:
        return false
      if lc != olcReclaimed:
        let rkind = rpkKindFor(gk, isSha1Key(oid))
        outSnap.packObjectLocs[oid] = PackRecordMeta(
          segId: locSeg,
          offset: locOff,
          recBytes: int(locRecBytesI32),
          rpkKind: rkind,
          uncompressedLen: int(uncompI32)
        )
        outSnap.packBlobLocs[oid] = (locSeg, locOff)

    var treeEnts: seq[GitTreeEntry]
    var cTree: Digest256
    var cParents: seq[Digest256]
    if lc != olcReclaimed:
      case gk
      of gokBlob:
        discard
      of gokTree:
        var teCnt: uint32
        if not readU32BE(buf, pos, teCnt): return false
        if not hasRemainingRecords(uint64(teCnt), 36, pos, payloadEnd): return false
        treeEnts = newSeq[GitTreeEntry](int(teCnt))
        for k in 0 ..< int(teCnt):
          if not readString16(buf, pos, treeEnts[k].mode): return false
          if not readString16(buf, pos, treeEnts[k].name): return false
          if not readBytesFixed[32](buf, pos, treeEnts[k].childOid): return false
      of gokCommit:
        var pCnt: uint16
        if not readBytesFixed[32](buf, pos, cTree): return false
        if not readU16BE(buf, pos, pCnt): return false
        if not hasRemainingRecords(uint64(pCnt), 32, pos, payloadEnd): return false
        cParents = newSeq[Digest256](int(pCnt))
        for k in 0 ..< int(pCnt):
          if not readBytesFixed[32](buf, pos, cParents[k]): return false

    st.gitObjects256[oid] = GitObject256Record(
      oid256: oid,
      kind: gk,
      lifecycle: lc,
      createdEpoch: int(crI32),
      tombstonedEpoch: int(tombI32),
      lastTouchedEpoch: int(touchI32),
      uncompressedLen: int(uncompI32),
      backedByPackBlobs: false,
      hasDiskLoc: hasLoc,
      diskSegId: locSeg,
      diskRecOffset: locOff,
      contentLoaded: false,
      treeEntries: treeEnts,
      commitTreeOid: cTree,
      commitParents: cParents
    )

  # Section 6: `gitRefs256`
  var refCount: uint32
  if not readU32BE(buf, pos, refCount): return false
  if not hasRemainingRecords(uint64(refCount), 34, pos, payloadEnd): return false
  st.gitRefs256 = initTable[string, Digest256](safeSnapTableCap(uint64(refCount)))
  for _ in 0'u32 ..< refCount:
    var rname: string
    var roid: Digest256
    if not readString16(buf, pos, rname): return false
    if not readBytesFixed[32](buf, pos, roid): return false
    st.gitRefs256[rname] = roid

  # Section 7: `handles` (also reconstructs entry-bound `coordPathMap` without duplicate strings!)
  var hCount: uint32
  if not readU32BE(buf, pos, hCount): return false
  if not hasRemainingRecords(uint64(hCount), 4200, pos, payloadEnd): return false
  st.handles = initTable[string, RoCaosHandle](safeSnapTableCap(uint64(hCount)))
  outSnap.coordPathMap = initTable[tuple[handleId: string, coords: ArgTreeCoords5], string](safeSnapTableCap(uint64(pbCount)))
  for _ in 0'u32 ..< hCount:
    var hid: string
    if not readString16(buf, pos, hid): return false
    if pos >= payloadEnd: return false
    let redByte = buf[pos]; inc pos
    if redByte > uint8(ord(high(MergeReducerKind))): return false
    var acl: uint32
    if not readU32BE(buf, pos, acl): return false
    if pos >= payloadEnd: return false
    let hrkByte = buf[pos]; inc pos
    if hrkByte > uint8(ord(high(RingModulusKind))): return false
    let h = st.registerHandle(hid, MergeReducerKind(redByte), acl)
    h.ringKind = RingModulusKind(hrkByte)
    h.liquidRing = initLiquidRing16(h.ringKind)
    h.solidRing = initSolidSisRing1024(h.ringKind)
    for i in 0 ..< LiquidLanes:
      if not readU32BE(buf, pos, h.liquidRing.lanes[i]): return false
    for i in 0 ..< SolidLanes:
      if not readU32BE(buf, pos, h.solidRing.lanes[i]): return false
    if not readU64BE(buf, pos, h.logSl2.a): return false
    if not readU64BE(buf, pos, h.logSl2.b): return false
    if not readU64BE(buf, pos, h.logSl2.c): return false
    if not readU64BE(buf, pos, h.logSl2.d): return false
    if not readU64BE(buf, pos, h.nextLogSeq): return false
    if pos >= payloadEnd: return false
    h.hasHeadCommit = buf[pos] != 0'u8; inc pos
    if not readBytesFixed[32](buf, pos, h.headCommitC): return false
    var liqOpsI32, solDiffI32: int32
    if not readI32BE(buf, pos, liqOpsI32): return false
    if not readI32BE(buf, pos, solDiffI32): return false
    h.liquidOpsSinceSeal = int(liqOpsI32)
    h.solidDiffsExpandedTotal = int(solDiffI32)

    var entCnt: uint32
    if not readU32BE(buf, pos, entCnt): return false
    if not hasRemainingRecords(uint64(entCnt), 84, pos, payloadEnd): return false
    h.entries = initTable[string, HandleEntry](safeSnapTableCap(uint64(entCnt)))
    if h.pinnedReducer == mrArgTreeCurry:
      h.flatArgCells = newSeqOfCap[RoCaosCell](int(entCnt))
    for _ in 0'u32 ..< entCnt:
      var epath: string
      var ecoords: ArgTreeCoords5
      var ecell: RoCaosCell
      var ecanIdx: uint32
      var eblob: Digest256
      var epdig: Digest256
      var ehlc: uint64
      if not readString16(buf, pos, epath): return false
      if not readBytesFixed[5](buf, pos, ecoords): return false
      if not readCell64(buf, pos, ecell): return false
      if not readU32BE(buf, pos, ecanIdx) or ecanIdx >= objCount: return false
      let ecan = objKeys[int(ecanIdx)]
      if pos >= payloadEnd: return false
      let eflags = buf[pos]; inc pos
      let ehasBlob = (eflags and 0x01'u8) != 0'u8
      let sameDigest = (eflags and 0x02'u8) != 0'u8
      if ehasBlob:
        var ebIdx: uint32
        if not readU32BE(buf, pos, ebIdx) or ebIdx >= pbCount: return false
        eblob = pbKeys[int(ebIdx)]
      if sameDigest:
        epdig = st.objects[ecan].invariantDigest
      else:
        if not readBytesFixed[32](buf, pos, epdig): return false
      if not readU64BE(buf, pos, ehlc): return false
      h.entries[epath] = HandleEntry(
        path: epath,
        argCoords: ecoords,
        cell: ecell,
        canonical: ecan,
        hasGitBlob: ehasBlob,
        gitBlobOid: eblob,
        payloadDigest: epdig,
        hlcTick: ehlc
      )
      if h.pinnedReducer == mrArgTreeCurry:
        h.flatArgCells.add(ecell)
      outSnap.coordPathMap[(hid, ecoords)] = epath

    var pdCnt: uint32
    if not readU32BE(buf, pos, pdCnt): return false
    if not hasRemainingRecords(uint64(pdCnt), 67, pos, payloadEnd): return false
    for _ in 0'u32 ..< pdCnt:
      var pkey: string
      var dLast, dNow: Digest256
      if not readString16(buf, pos, pkey): return false
      if pos >= payloadEnd: return false
      let dflags = buf[pos]; inc pos
      if not readBytesFixed[32](buf, pos, dLast): return false
      if not readBytesFixed[32](buf, pos, dNow): return false
      h.pendingDiffs[pkey] = PendingKeyDiff(
        hadAtLastSeal: (dflags and 0x01'u8) != 0'u8,
        digestAtLastSeal: dLast,
        hasNow: (dflags and 0x02'u8) != 0'u8,
        digestNow: dNow
      )

    var scCnt: uint32
    if not readU32BE(buf, pos, scCnt): return false
    if not hasRemainingRecords(uint64(scCnt), CellBytes, pos, payloadEnd): return false
    h.sealCells = newSeq[RoCaosCell](int(scCnt))
    for k in 0 ..< int(scCnt):
      if not readCell64(buf, pos, h.sealCells[k]): return false
    var ccCnt: uint32
    if not readU32BE(buf, pos, ccCnt): return false
    if not hasRemainingRecords(uint64(ccCnt), CellBytes, pos, payloadEnd): return false
    h.conflictCells = newSeq[RoCaosCell](int(ccCnt))
    for k in 0 ..< int(ccCnt):
      if not readCell64(buf, pos, h.conflictCells[k]): return false

  # Section 8: Extra `coordPathMap` overrides grouped by `handleId`
  var cpHandleCnt: uint32
  if not readU32BE(buf, pos, cpHandleCnt): return false
  if not hasRemainingRecords(uint64(cpHandleCnt), 6, pos, payloadEnd): return false
  for _ in 0'u32 ..< cpHandleCnt:
    var chid: string
    var itemCnt: uint32
    if not readString16(buf, pos, chid): return false
    if not readU32BE(buf, pos, itemCnt): return false
    if not hasRemainingRecords(uint64(itemCnt), 7, pos, payloadEnd): return false
    for _ in 0'u32 ..< itemCnt:
      var ccoords: ArgTreeCoords5
      var cpath: string
      if not readBytesFixed[5](buf, pos, ccoords): return false
      if not readString16(buf, pos, cpath): return false
      outSnap.coordPathMap[(chid, ccoords)] = ensureMove(cpath)

  if ver >= IndexSnapshotVersionFramed:
    var locCnt: uint32
    if not readU32BE(buf, pos, locCnt): return false
    if not hasRemainingRecords(uint64(locCnt), 85, pos, payloadEnd): return false
    outSnap.packObjectLocs.hot.clear()
    outSnap.packBlobLocs.hot.clear()
    for _ in 0'u32 ..< locCnt:
      var oid: Digest256
      var meta: PackRecordMeta
      var recBytesU32, uncompU32: uint32
      if not readBytesFixed[32](buf, pos, oid): return false
      if not readU32BE(buf, pos, meta.segId): return false
      if not readU64BE(buf, pos, meta.offset): return false
      if not readU32BE(buf, pos, recBytesU32): return false
      if pos >= payloadEnd: return false
      meta.rpkKind = buf[pos]; inc pos
      if not readU32BE(buf, pos, uncompU32): return false
      if not readBytesFixed[32](buf, pos, meta.baseOid): return false
      meta.recBytes = int(recBytesU32)
      meta.uncompressedLen = int(uncompU32)
      if meta.rpkKind notin PackKinds or meta.recBytes < PackMinRecordBytes or
         meta.segId notin outSnap.segments or outSnap.segments[meta.segId].unlinked or
         meta.offset + uint64(meta.recBytes) > outSnap.segments[meta.segId].committedBytes:
        return false
      outSnap.packObjectLocs[oid] = meta
      outSnap.packBlobLocs[oid] = (meta.segId, meta.offset)

  outSnap.cold = ColdTier()
  if hasCold and
     not readColdSection(buf, pos, payloadEnd, dir, outSnap.segments, outSnap.cold):
    return false
  outSnap.cold.attachColdTier(st, outSnap.packObjectLocs, outSnap.packBlobLocs)

  if ver >= IndexSnapshotVersionRecipes:
    var recipeCount: uint32
    if not readU32BE(buf, pos, recipeCount) or
       not hasRemainingRecords(uint64(recipeCount), 72, pos, payloadEnd): return false
    for _ in 0'u32 ..< recipeCount:
      var oid, baseOid: Digest256
      var entries: seq[GitTreeEntry]
      if not readTreeRecipe(buf, pos, payloadEnd, st.gitObjects256, oid, baseOid, entries) or
         oid notin st.gitObjects256: return false
      var grec = st.gitObjects256[oid]
      if oid notin st.gitObjects256.hot or grec.kind != gokTree or grec.hasDiskLoc or grec.lifecycle == olcReclaimed or
         grec.isTreeRecipe or grec.treeEntries.len > 0 or oid in outSnap.packObjectLocs or
         serializeTreeRecipe(entries, isSha1Key(oid)).len != grec.uncompressedLen:
        return false
      grec.isTreeRecipe = true
      grec.treeEntries = entries
      grec.recipeBase = baseOid
      st.gitObjects256[oid] = grec

  if ver >= IndexSnapshotVersionWorkspaces:
    proc decodeSnapWorkspaceEntries(src: openArray[byte], p: var int, pEnd: int,
                                    sha1Ns: bool, outState: var LtWorkspaceState): bool =
      var wsSt = newLtWorkspaceState(sha1Ns)
      var leafCnt: uint32
      if not readU32BE(src, p, leafCnt) or
         not hasRemainingRecords(uint64(leafCnt), 43, p, pEnd):
        return false
      for _ in 0'u32 ..< leafCnt:
        var lpath, lmode: string
        var loid: Digest256
        if not readString16(src, p, lpath) or p > pEnd: return false
        if not readString16(src, p, lmode) or p > pEnd: return false
        if not readBytesFixed[32](src, p, loid) or p > pEnd: return false
        if not isValidCanonicalGitPath(lpath) or not isValidLeafMode(lmode) or
           isSha1Key(loid) != sha1Ns or lpath in wsSt.leaves or
           not canPlaceLeafAt(wsSt, lpath):
          return false
        if lmode == "160000":
          if loid in st.gitObjects256 and st.gitObjects256[loid].lifecycle != olcReclaimed:
            if st.gitObjects256[loid].kind != gokCommit:
              return false
        else:
          if loid notin st.gitObjects256 or st.gitObjects256[loid].lifecycle != olcLive or
             st.gitObjects256[loid].kind != gokBlob:
            return false
        wsSt.leaves[lpath] = (mode: lmode, oid: loid)
        wsSt.addAncestorDirCounts(lpath)
        ltHashAddInPlace(wsSt.ltHash, ltHashForLeaf(sha1Ns, lmode, lpath, loid))

      var mntCnt: uint32
      if not readU32BE(src, p, mntCnt) or
         not hasRemainingRecords(uint64(mntCnt), 37, p, pEnd):
        return false
      for _ in 0'u32 ..< mntCnt:
        var mpref, chint: string
        var csid: Digest256
        if not readString16(src, p, mpref) or p > pEnd: return false
        if not readBytesFixed[32](src, p, csid) or p > pEnd: return false
        if not readString16(src, p, chint) or p > pEnd: return false
        if not isValidCanonicalGitPath(mpref) or
           (chint.len > 0 and not isValidWorkspaceId(chint)) or
           not canPlaceMountAt(wsSt, mpref, allowReplaceSameMount = false) or
           csid notin st.pinnedMountSnapshots or
           st.pinnedMountSnapshots[csid].sha1Namespace != sha1Ns:
          return false
        wsSt.mounts[mpref] = (childStepId: csid, childHintId: chint)
        wsSt.addAncestorDirCounts(mpref)
        ltHashAddInPlace(wsSt.ltHash, ltHashForMount(sha1Ns, mpref, csid))

      outState = wsSt
      true

    template snapSlice: untyped = buf.toOpenArray(0, payloadEnd - 1)
    var snapCount: uint32
    if not readU32BE(snapSlice, pos, snapCount) or
       not hasRemainingRecords(uint64(snapCount), 2217, pos, payloadEnd):
      return false
    for _ in 0'u32 ..< snapCount:
      var sid: Digest256
      if not readBytesFixed[32](snapSlice, pos, sid) or pos >= payloadEnd: return false
      let sha1Byte = snapSlice[pos]; inc pos
      if sha1Byte > 1'u8 or sid in st.pinnedMountSnapshots: return false
      var ltBytes: array[LtHashSerializedBytes, byte]
      var storedLt: LtHash1024
      if not readBytesFixed[LtHashSerializedBytes](snapSlice, pos, ltBytes): return false
      if not deserializeLtHash1024(ltBytes, storedLt) or ltHashStepId(storedLt) != sid:
        return false
      var snapState: LtWorkspaceState
      if not decodeSnapWorkspaceEntries(snapSlice, pos, payloadEnd, sha1Byte == 1'u8, snapState):
        return false
      if snapState.ltHash != storedLt:
        return false
      snapState.frozen = true
      snapState.cachedStepId = sid
      snapState.stepIdValid = true
      var mDepth = 0
      var dErr: string
      if not st.checkSnapshotMountClosureAndDepth(snapState, mDepth, dErr):
        return false
      st.pinnedMountSnapshots[sid] = snapState

    var wsCount: uint32
    if not readU32BE(snapSlice, pos, wsCount) or
       (wsCount == 0'u32 and ver == IndexSnapshotVersionWorkspaces) or
       not hasRemainingRecords(uint64(wsCount), 2212, pos, payloadEnd):
      return false
    for _ in 0'u32 ..< wsCount:
      var wid: string
      if not readString16(snapSlice, pos, wid) or pos >= payloadEnd: return false
      if not isValidWorkspaceId(wid) or wid in st.workspaces: return false
      let wflags = snapSlice[pos]; inc pos
      if (wflags and 0xF8'u8) != 0'u8: return false
      let sha1Ns = (wflags and 0x01'u8) != 0'u8
      let isFrozen = (wflags and 0x02'u8) != 0'u8
      let reusesPinned = (wflags and 0x04'u8) != 0'u8
      var sid: Digest256
      var ltBytes: array[LtHashSerializedBytes, byte]
      var storedLt: LtHash1024
      if not readBytesFixed[32](snapSlice, pos, sid): return false
      if not readBytesFixed[LtHashSerializedBytes](snapSlice, pos, ltBytes): return false
      if not deserializeLtHash1024(ltBytes, storedLt) or ltHashStepId(storedLt) != sid:
        return false
      if reusesPinned:
        if (not isFrozen) or sid notin st.pinnedMountSnapshots or
           st.pinnedMountSnapshots[sid].sha1Namespace != sha1Ns or
           st.pinnedMountSnapshots[sid].ltHash != storedLt:
          return false
        st.workspaces[wid] = LtWorkspace(workspaceId: wid, state: st.pinnedMountSnapshots[sid])
      else:
        var wsState: LtWorkspaceState
        if not decodeSnapWorkspaceEntries(snapSlice, pos, payloadEnd, sha1Ns, wsState):
          return false
        if wsState.ltHash != storedLt:
          return false
        wsState.frozen = isFrozen
        wsState.cachedStepId = sid
        wsState.stepIdValid = true
        var mDepth = 0
        var dErr: string
        if not st.checkSnapshotMountClosureAndDepth(wsState, mDepth, dErr):
          return false
        if isFrozen and sid notin st.pinnedMountSnapshots:
          st.pinnedMountSnapshots[sid] = wsState
        st.workspaces[wid] = LtWorkspace(workspaceId: wid, state: wsState)

  for oid in outSnap.packObjectLocs.hot.keys:
    if (oid in st.gitObjects256 and st.gitObjects256[oid].lifecycle == olcReclaimed) or
       (oid in st.packBlobs and st.packBlobs[oid].lifecycle == olcReclaimed) or
       (oid notin st.gitObjects256 and oid notin st.packBlobs):
      st.ghostBases.incl(oid)

  if pos != payloadEnd:
    return false
  outSnap.store = st
  true
