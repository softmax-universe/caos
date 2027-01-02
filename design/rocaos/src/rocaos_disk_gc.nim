# Included by `rocaos_disk.nim`: epochs, two-stage GC and sparse compaction.

proc advanceEpoch*(ds: RoCaosDiskStore, alignPageOnEpoch: bool = true) =
  ds.checkNotPoisoned()
  doAssert ds.isOpen
  ds.flushDirtyTouchesToWal()
  if alignPageOnEpoch:
    ds.queuePageAlignCells()
  ds.store.advanceEpoch()
  let empty: array[0, byte] = []
  ds.queueWalFrame(walAdvanceEpoch, empty)
  ds.maybeAutoSync()

proc setCommitHorizon*(ds: RoCaosDiskStore, maxParentDepth: int) =
  ## `<= 0` is unlimited. Takes effect at the next GC; logged in the WAL and kept in `index.snap`.
  ds.checkNotPoisoned()
  doAssert ds.isOpen
  let depth = clamp(maxParentDepth, 0, int(high(int32)))
  if depth == ds.store.commitHorizonDepth:
    return
  ds.flushDirtyTouchesToWal()
  ds.store.setCommitHorizon(depth)
  var body: seq[byte]
  body.putI32BE(int32(depth))
  ds.queueWalFrame(walSetCommitHorizon, body)
  ds.maybeAutoSync()

proc sweepGcStage1Tombstone*(ds: RoCaosDiskStore): int =
  ds.checkNotPoisoned()
  doAssert ds.isOpen
  ds.flushDirtyTouchesToWal()
  result = ds.store.sweepGcStage1Tombstone()
  ds.ridxAfterGc()
  let empty: array[0, byte] = []
  ds.queueWalFrame(walGcStage1, empty)
  ds.maybeAutoSync()

proc releaseColdSegment(ds: RoCaosDiskStore, segId: uint32) =
  ## Before the WAL frame that unlinks `segId`: a crash after it must not leave an
  ## `index.snap` whose replay needs that segment (`noteSnapshotSegments`).
  ds.pinnedHot.incl(segId)
  ds.thawSegment(segId)
  if segId in ds.snapColdSegs:
    ds.writeIndexSnapshot()

proc unlinkZeroLiveSealedSegment(ds: RoCaosDiskStore, segId: uint32): int64 =
  ## Commits `walUnlinkPackSegment(segId)` durably to `handles.wal` FIRST, then closes &
  ## physically `posix.unlink`s `pack_delta.<segId:06d>.slab` and `fsync`s `ds.dir` (`P10`).
  ds.releaseColdSegment(segId)
  var seg = ds.segments[segId]
  doAssert seg.sealed and (not seg.unlinked) and segId < ds.activeSegId and
           seg.nonReclaimedRecordCount == 0
  let reclaimedBytes = int64(seg.committedBytes)
  var body: seq[byte]
  body.putU32BE(segId)
  ds.queueWalFrame(walUnlinkPackSegment, body)
  ds.syncOrdered()

  if seg.fd >= 0:
    discard posix.close(seg.fd)
  seg.fd = -1
  seg.unlinked = true
  ds.segments[segId] = seg

  ds.ridxDrop(segId)
  discard unlinkIdempotent(packSegmentPath(ds.dir, segId))
  fsyncDirectory(ds.dir)
  inc ds.segmentsUnlinkedTotal
  reclaimedBytes

proc sweepGcStage2Reclaim*(ds: RoCaosDiskStore): int =
  ds.checkNotPoisoned()
  doAssert ds.isOpen
  ds.flushDirtyTouchesToWal()
  result = ds.store.sweepGcStage2Reclaim()
  ds.thawPartial()
  adjustSegCountersOnReclaim(ds.segments, ds.packObjectLocs, ds.packBlobLocs, ds.store)

  var deadCells: seq[CanonicalC32]
  for c in ds.canonicalCellSpans.keys:
    if c in ds.store.objects and ds.store.objects[c].lifecycle == olcReclaimed:
      deadCells.add(c)
  for c in deadCells: ds.canonicalCellSpans.del(c)
  ds.ridxAfterGc()

  let empty: array[0, byte] = []
  ds.queueWalFrame(walGcStage2, empty)

  # Zero-move physical `unlink` of any sealed segment whose non-reclaimed record count reached `0`!
  var zeroLiveSealed: seq[uint32]
  for sid, seg in ds.segments:
    if seg.sealed and (not seg.unlinked) and sid < ds.activeSegId and seg.nonReclaimedRecordCount == 0:
      zeroLiveSealed.add(sid)
  zeroLiveSealed.sort()

  if zeroLiveSealed.len > 0:
    for sid in zeroLiveSealed:
      discard ds.unlinkZeroLiveSealedSegment(sid)
  else:
    ds.maybeAutoSync()

proc compactSparseSegments*(ds: RoCaosDiskStore,
                            maxLiveRatio: float = 0.25): SegmentCompactionStats =
  ## Copy-forward compaction of sparse sealed segments (`live+tombstoned bytes / segment bytes <= maxLiveRatio`):
  ##   1. Copies surviving `RPK1` records verbatim into the active head segment and `posix.fsync`s
  ##      the destination segment(s) FIRST.
  ##   2. Writes & `posix.fsync`s `walEvacuatePackSegment(oldSegId, remappedLocs)` in `handles.wal`
  ##      SECOND (atomically switching in-memory `(segId, offset)` pointers).
  ##   3. Closes & `posix.unlink`s `pack_delta.<oldSegId:06d>.slab` + `fsyncDirectory(dir)` LAST.
  ds.checkNotPoisoned()
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  ds.flushDirtyTouchesToWal()
  ds.syncOrdered()

  var candidateIds: seq[uint32]
  for sid, seg in ds.segments:
    if seg.sealed and (not seg.unlinked) and sid < ds.activeSegId:
      candidateIds.add(sid)
  candidateIds.sort()

  for oldSegId in candidateIds:
    let oldSeg = ds.segments[oldSegId]
    if oldSeg.unlinked or (not oldSeg.sealed) or oldSegId >= ds.activeSegId:
      continue
    inc result.segmentsEvaluated

    if oldSeg.nonReclaimedRecordCount == 0:
      result.bytesReclaimedOnDisk += ds.unlinkZeroLiveSealedSegment(oldSegId)
      inc result.segmentsCompacted
      continue

    let ratio = float(oldSeg.nonReclaimedRecordBytes) / float(max(1'u64, oldSeg.committedBytes))
    if ratio > maxLiveRatio:
      continue

    ds.releaseColdSegment(oldSegId)

    # Gather surviving (`olcLive` or `olcTombstoned`) records in ascending file-offset order
    type SurvivingRec = tuple[oid: Digest256, meta: PackRecordMeta]
    var surviving: seq[SurvivingRec]
    var totalEvacBytes = 0'u64
    for oid, meta in ds.packObjectLocs:
      if meta.segId == oldSegId:
        surviving.add((oid, meta))
        totalEvacBytes += uint64(meta.recBytes)
    surviving.sort(proc(a, b: SurvivingRec): int = cmp(a.meta.offset, b.meta.offset))

    if surviving.len == 0:
      var zseg = ds.segments[oldSegId]
      zseg.nonReclaimedRecordCount = 0
      zseg.nonReclaimedRecordBytes = 0'i64
      ds.segments[oldSegId] = zseg
      result.bytesReclaimedOnDisk += ds.unlinkZeroLiveSealedSegment(oldSegId)
      inc result.segmentsCompacted
      continue

    # If all evacuated records fit cleanly in a fresh segment but overflow the current active head,
    # roll the active head upfront so evacuation stays single-destination and zero-waste!
    var actSeg = ds.segments[ds.activeSegId]
    if actSeg.queuedEndOffset > 0'u64 and
       actSeg.queuedEndOffset + totalEvacBytes > uint64(ds.maxSegmentBytes) and
       totalEvacBytes <= uint64(ds.maxSegmentBytes):
      discard ds.rollPackSegment(emitWalFrame = true)
      ds.syncOrdered()

    type EvacPlaced = tuple[oid: Digest256, newSegId: uint32, newOffset: uint64, meta: PackRecordMeta]
    var placed = newSeqOfCap[EvacPlaced](surviving.len)
    var touchedDstSegs = initHashSet[uint32]()

    ds.ridxHold = true
    defer: ds.ridxHold = false
    for item in surviving:
      var rkind: uint8
      var payBytes, fullRecBytes: seq[byte]
      let okRead = ds.preadVerifiedPackRecord(
        oldSegId, item.meta.offset, item.oid, rkind, payBytes, fullRecBytes
      )
      checkDiskInvariant(
        okRead and fullRecBytes.len == item.meta.recBytes,
        "Failed RPK1 checksum audit while evacuating sparse segment " & $oldSegId
      )

      var curDst = ds.segments[ds.activeSegId]
      if curDst.queuedEndOffset > 0'u64 and
         curDst.queuedEndOffset + uint64(fullRecBytes.len) > uint64(ds.maxSegmentBytes):
        discard ds.rollPackSegment(emitWalFrame = true)
        curDst = ds.segments[ds.activeSegId]

      let dstSegId = ds.activeSegId
      let dstOff = curDst.queuedEndOffset
      for b in fullRecBytes:
        curDst.pendingBytes.add(b)
      curDst.queuedEndOffset += uint64(fullRecBytes.len)
      ds.packEndOffset = curDst.queuedEndOffset
      ds.segments[dstSegId] = curDst
      touchedDstSegs.incl(dstSegId)

      placed.add((item.oid, dstSegId, dstOff, item.meta))
      ds.ridxNoteRecord(dstSegId, item.oid)
      result.bytesCopiedForward += int64(fullRecBytes.len)
      inc result.recordsEvacuated

    # STEP 1 (CRASH ORDER): Write & `posix.fsync` destination active segment(s) FIRST!
    var dstIds: seq[uint32]
    for dsid in touchedDstSegs: dstIds.add(dsid)
    dstIds.sort()
    for dsid in dstIds:
      var dseg = ds.segments[dsid]
      if dseg.pendingBytes.len > 0:
        writeAllFd(dseg.fd, dseg.pendingBytes)
        dseg.committedBytes += uint64(dseg.pendingBytes.len)
        dseg.pendingBytes.setLen(0)
        ds.segments[dsid] = dseg
        fsyncChecked(dseg.fd)
        inc ds.fsyncCountPack

    # STEP 2 (CRASH ORDER): Write & `posix.fsync` atomic `walEvacuatePackSegment` in `handles.wal` SECOND,
    # and switch in-memory `(segId, offset)` locations together with the WAL commit!
    var walBody = newSeqOfCap[byte](8 + placed.len * 85)
    walBody.putU32BE(oldSegId)
    walBody.putU32BE(uint32(placed.len))
    for p in placed:
      walBody.putBytes32(p.oid)
      walBody.putU32BE(p.newSegId)
      walBody.putU64BE(p.newOffset)
      walBody.putU32BE(uint32(p.meta.recBytes))
      walBody.add(p.meta.rpkKind)
      walBody.putU32BE(uint32(p.meta.uncompressedLen))
      walBody.putBytes32(p.meta.baseOid)
    ds.queueWalFrame(walEvacuatePackSegment, walBody)
    ds.syncOrdered()

    for p in placed:
      ds.snapColdSegs.noteRecordMoved(oldSegId, p.newSegId)
      var newMeta = p.meta
      newMeta.segId = p.newSegId
      newMeta.offset = p.newOffset
      ds.packObjectLocs[p.oid] = newMeta
      ds.packBlobLocs[p.oid] = (p.newSegId, p.newOffset)
      ds.store.setPackBlobDiskLoc(p.oid, p.newSegId, p.newOffset)
      var dseg = ds.segments[p.newSegId]
      inc dseg.nonReclaimedRecordCount
      dseg.nonReclaimedRecordBytes += int64(p.meta.recBytes)
      ds.segments[p.newSegId] = dseg
    ds.ridxHold = false

    var oseg = ds.segments[oldSegId]
    let oldFileBytes = int64(oseg.committedBytes)
    if oseg.fd >= 0:
      discard posix.close(oseg.fd)
    oseg.fd = -1
    oseg.unlinked = true
    oseg.nonReclaimedRecordCount = 0
    oseg.nonReclaimedRecordBytes = 0'i64
    ds.segments[oldSegId] = oseg

    # STEP 3 (CRASH ORDER): Physically `posix.unlink` old sealed segment & `fsyncDirectory` LAST!
    ds.ridxDrop(oldSegId)
    discard unlinkIdempotent(packSegmentPath(ds.dir, oldSegId))
    fsyncDirectory(ds.dir)
    inc ds.segmentsUnlinkedTotal
    inc result.segmentsCompacted
    result.bytesReclaimedOnDisk += (oldFileBytes - int64(totalEvacBytes))
    ds.ridxSealPending()
